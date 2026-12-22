//! Per-render storage for `content_for` captured blocks.
//!
//! A view (or partial) captures named HTML fragments with
//! `<% content_for "name" do %> ... <% end %>`; the layout later reads them
//! back via `<%= yield "name" %>` (or the `content_for("name")` read-form)
//! and the `content_for?("name")` predicate. The fragments must survive from
//! the view render into the layout render without threading a store through
//! every render-function signature — rendering is synchronous and
//! single-threaded per request, so the store lives in a thread-local,
//! matching the engine's other per-render state (lenient-vars mode,
//! `BUILTINS_RC`).
//!
//! A component block has slots of its own: what its body captures is read by
//! that component's `yield "x"`, not by the next component's on the page
//! (one store for the page gave the second panel the first one's footer as
//! well). A capture the component does not read goes on to the page, so a
//! `content_for "scripts"` written inside a component block still reaches the
//! layout.

use std::cell::RefCell;
use std::collections::HashMap;

/// One captured fragment.
#[derive(Clone, Debug)]
struct Piece {
    html: String,
    /// Handed on by a component block that did not read it: for the layout,
    /// not for another component's slot of that name.
    from_block: bool,
}

#[derive(Clone, Debug, Default)]
struct Slot {
    pieces: Vec<Piece>,
    /// A `yield` wrote it: it goes no further than its component.
    used: bool,
}

type Slots = HashMap<String, Slot>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeKind {
    /// A component block whose body is being rendered: captures land here.
    Body,
    /// The same block once its component's template renders: it reads the
    /// slots, and what it captures itself is for the page around it.
    Template,
    /// A partial or component rendered from inside: the slots of a body still
    /// being captured are not its own.
    Include,
}

#[derive(Clone, Debug)]
struct Scope {
    kind: ScopeKind,
    slots: Slots,
}

#[derive(Clone, Debug, Default)]
struct Store {
    page: Slots,
    scopes: Vec<Scope>,
}

impl Store {
    /// Where a capture goes: the innermost component block whose body is
    /// being rendered, else the page.
    fn target(&mut self) -> &mut Slots {
        let body = self
            .scopes
            .iter()
            .rposition(|scope| scope.kind == ScopeKind::Body);
        match body {
            Some(i) => &mut self.scopes[i].slots,
            None => &mut self.page,
        }
    }

    /// Give the captured pieces of `name` to `read`, or `None` when the code
    /// rendering now has no such slot.
    fn read<T>(&mut self, name: &str, read: impl FnOnce(&mut Slot, bool) -> T) -> Option<T> {
        let mut included = false;
        let mut in_component = false;
        for scope in self.scopes.iter_mut().rev() {
            match scope.kind {
                ScopeKind::Include => included = true,
                ScopeKind::Body if included => {}
                ScopeKind::Body => {
                    if let Some(slot) = scope.slots.get_mut(name) {
                        return Some(read(slot, true));
                    }
                }
                ScopeKind::Template => {
                    if let Some(slot) = scope.slots.get_mut(name) {
                        if slot.pieces.iter().any(|piece| !piece.from_block) {
                            return Some(read(slot, false));
                        }
                    }
                    in_component = true;
                    break;
                }
            }
        }
        let slot = self.page.get_mut(name)?;
        if in_component && slot.pieces.iter().all(|piece| piece.from_block) {
            return None;
        }
        Some(read(slot, !in_component))
    }
}

crate::request_local! {
    static CONTENT_FOR: RefCell<Option<Store>> = const { RefCell::new(None) };
}

/// RAII guard for the per-render `content_for` store.
///
/// The frame that installed the store clears it on drop, so captures never
/// leak into the next render on the same worker thread. Nested frames
/// (partials rendered inside a view) join the active store and, on drop,
/// leave it with the scopes it had.
pub struct ContentForFrame {
    owned: bool,
    depth: usize,
}

/// Install a fresh store if none is active (the returned guard owns it and
/// clears it on drop). If a store is already active — a partial rendered
/// inside a view — join it so captures land in the outer render's store.
pub fn ensure_frame() -> ContentForFrame {
    CONTENT_FOR.with(|store| {
        let mut store = store.borrow_mut();
        match store.as_mut() {
            None => {
                *store = Some(Store::default());
                ContentForFrame {
                    owned: true,
                    depth: 0,
                }
            }
            Some(store) => {
                let depth = store.scopes.len();
                if depth > 0 {
                    store.scopes.push(Scope {
                        kind: ScopeKind::Include,
                        slots: Slots::default(),
                    });
                }
                ContentForFrame {
                    owned: false,
                    depth,
                }
            }
        }
    })
}

impl Drop for ContentForFrame {
    fn drop(&mut self) {
        if self.owned {
            CONTENT_FOR.with(|store| store.borrow_mut().take());
        } else {
            truncate(self.depth);
        }
    }
}

/// A component block starts: its body's captures are its own slots.
pub(crate) fn open_block() {
    with_store(|store| {
        store.scopes.push(Scope {
            kind: ScopeKind::Body,
            slots: Slots::default(),
        });
    });
}

/// The innermost block's body is captured, its component's template renders.
pub(crate) fn enter_component() {
    with_store(|store| {
        if let Some(scope) = store.scopes.last_mut() {
            scope.kind = ScopeKind::Template;
        }
    });
}

/// The innermost block is rendered: the captures its component did not read
/// go to the code around it.
pub(crate) fn close_block() {
    with_store(|store| {
        let Some(scope) = store.scopes.pop() else {
            return;
        };
        for (name, slot) in scope.slots {
            if slot.used {
                continue;
            }
            let html = slot.pieces.into_iter().map(|piece| piece.html);
            let target = store.target().entry(name).or_default();
            target.pieces.extend(html.map(|html| Piece {
                html,
                from_block: true,
            }));
        }
    });
}

/// How many blocks and includes are open, for [`truncate`].
pub(crate) fn depth() -> usize {
    with_store(|store| store.scopes.len()).unwrap_or(0)
}

/// Drop the blocks opened past `depth`, with what they captured: a render
/// that failed, or a jump, left them open.
pub(crate) fn truncate(depth: usize) {
    with_store(|store| store.scopes.truncate(depth));
}

/// Drop the `count` innermost blocks and what they captured.
pub(crate) fn abandon_blocks(count: usize) {
    with_store(|store| {
        let depth = store.scopes.len().saturating_sub(count);
        store.scopes.truncate(depth);
    });
}

fn with_store<T>(run: impl FnOnce(&mut Store) -> T) -> Option<T> {
    CONTENT_FOR.with(|store| store.borrow_mut().as_mut().map(run))
}

/// The store as [`snapshot`] found it.
#[derive(Clone, Debug)]
pub struct Saved(Option<Store>);

/// The store's current contents, to put back with [`restore`].
/// A view that fails puts back what it captured.
pub(crate) fn snapshot() -> Saved {
    Saved(CONTENT_FOR.with(|c| c.borrow().clone()))
}

/// Put back what [`snapshot`] returned.
pub(crate) fn restore(saved: Saved) {
    CONTENT_FOR.with(|c| *c.borrow_mut() = saved.0);
}

/// Append captured HTML under a name. Repeated captures for the same name
/// concatenate in document order (Rails semantics). No-op when no frame is
/// active (node-level rendering outside a `TemplateCache` render).
pub fn append(name: &str, html: &str) {
    soli_ctx::render_reads::note_request();
    with_store(|store| {
        let slot = store.target().entry(name.to_string()).or_default();
        slot.pieces.push(Piece {
            html: html.to_string(),
            from_block: false,
        });
    });
}

/// Captured content for a name, if any.
pub fn get(name: &str) -> Option<String> {
    soli_ctx::render_reads::note_request();
    with_store(|store| {
        store.read(name, |slot, all| {
            slot.used = true;
            slot.pieces
                .iter()
                .filter(|piece| all || !piece.from_block)
                .map(|piece| piece.html.as_str())
                .collect()
        })
    })
    .flatten()
}

/// Whether non-empty content was captured under a name. An empty capture
/// counts as absent, mirroring Rails' `content_for?` blank check.
pub fn has(name: &str) -> bool {
    soli_ctx::render_reads::note_request();
    with_store(|store| {
        store.read(name, |slot, all| {
            slot.pieces
                .iter()
                .any(|piece| (all || !piece.from_block) && !piece.html.is_empty())
        })
    })
    .flatten()
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_frame_clears_on_drop() {
        {
            let _frame = ensure_frame();
            append("head", "<script></script>");
            assert_eq!(get("head").as_deref(), Some("<script></script>"));
        }
        assert_eq!(get("head"), None);
    }

    #[test]
    fn nested_frame_joins_and_does_not_clear() {
        let _outer = ensure_frame();
        {
            let _inner = ensure_frame();
            append("head", "from-partial");
        }
        // Inner drop must not wipe the outer frame's store.
        assert_eq!(get("head").as_deref(), Some("from-partial"));
    }

    #[test]
    fn append_concatenates_in_order() {
        let _frame = ensure_frame();
        append("head", "one");
        append("head", "two");
        assert_eq!(get("head").as_deref(), Some("onetwo"));
    }

    #[test]
    fn append_without_frame_is_noop() {
        append("head", "lost");
        assert_eq!(get("head"), None);
        assert!(!has("head"));
    }

    #[test]
    fn has_requires_non_empty_content() {
        let _frame = ensure_frame();
        assert!(!has("head"));
        append("head", "");
        assert!(!has("head"));
        append("head", "x");
        assert!(has("head"));
    }
}

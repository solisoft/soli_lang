//! What linting a file needs to know of the application's other files, read
//! once for a whole run: the names they declare, and which models are
//! tenant-owned. `soli lint` hands one [`AppIndex`] to every [`crate::Linter`];
//! reading them again for each file made the run quadratic.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use soli_syntax::ast::stmt::Program;

use crate::app_layout::{self, APP_GLOBAL_DIRS, HELPER_DIRS};
use crate::rules::tenant::{TenantFacts, MODEL_DIR};

/// The applications met so far, by the parent of their `app/`.
#[derive(Default)]
pub struct AppIndex {
    apps: RefCell<HashMap<PathBuf, Rc<AppFacts>>>,
}

impl AppIndex {
    pub(crate) fn app(&self, root: &Path) -> Rc<AppFacts> {
        if let Some(facts) = self.apps.borrow().get(root) {
            return facts.clone();
        }
        let facts = Rc::new(AppFacts::read(root));
        self.apps
            .borrow_mut()
            .insert(root.to_path_buf(), facts.clone());
        facts
    }
}

/// What the files of one application declare.
pub(crate) struct AppFacts {
    /// The top-level names of every auto-loaded file and view helper.
    pub names: Rc<HashSet<String>>,
    /// Each file of `app/models`, by its canonical path, in loading order.
    models: Vec<(PathBuf, TenantFacts)>,
    /// The tenant-owned models, for a file that declares no class.
    tenant_models: Rc<HashMap<String, String>>,
}

impl AppFacts {
    fn read(root: &Path) -> Self {
        let mut names = HashSet::new();
        let mut models = Vec::new();
        let model_dir = root.join(MODEL_DIR);
        for dir in APP_GLOBAL_DIRS.iter().chain(HELPER_DIRS) {
            for path in app_layout::files_with_extension(&root.join(dir), "sl") {
                let is_model = path.starts_with(&model_dir);
                let is_spec = app_layout::is_slice_spec(&path);
                if is_spec && !is_model {
                    continue;
                }
                let Some(program) = app_layout::parse_file(&path) else {
                    continue;
                };
                if !is_spec {
                    crate::rules::scope::collect_program_names(&program.statements, &mut names);
                }
                if is_model {
                    let mut facts = TenantFacts::default();
                    facts.collect(&program.statements);
                    models.push((path.canonicalize().unwrap_or(path), facts));
                }
            }
        }
        let mut all = TenantFacts::default();
        for (_, facts) in &models {
            all.merge(facts);
        }
        Self {
            names: Rc::new(names),
            models,
            tenant_models: Rc::new(all.resolve()),
        }
    }

    /// The tenant-owned models visible from the file `program` was read from:
    /// those of `app/models` (that file left out, its declarations come from
    /// `program`), resolved together with the ones `program` declares.
    pub(crate) fn tenant_models(
        &self,
        program: &Program,
        file: Option<&Path>,
    ) -> Rc<HashMap<String, String>> {
        let mut own = TenantFacts::default();
        own.collect(&program.statements);
        let file = file.and_then(|file| file.canonicalize().ok());
        let is_model = file
            .as_ref()
            .is_some_and(|file| self.models.iter().any(|(path, _)| path == file));
        if own.is_empty() && !is_model {
            return self.tenant_models.clone();
        }
        let mut facts = TenantFacts::default();
        for (path, declared) in &self.models {
            if file.as_ref() != Some(path) {
                facts.merge(declared);
            }
        }
        facts.merge(&own);
        Rc::new(facts.resolve())
    }
}

/// The names a file can read: its own and, shared by every file of a run, the
/// application's.
#[derive(Clone, Default)]
pub struct Names {
    own: HashSet<String>,
    app: Rc<HashSet<String>>,
    /// Names the application declares that do not count here.
    hidden: HashSet<String>,
}

impl Names {
    pub fn contains(&self, name: &str) -> bool {
        self.own.contains(name) || (self.app.contains(name) && !self.hidden.contains(name))
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &String> {
        let app = self.app.iter().filter(|name| {
            !self.own.contains(name.as_str()) && !self.hidden.contains(name.as_str())
        });
        self.own.iter().chain(app)
    }

    /// The same names without `hidden`.
    pub(crate) fn without(&self, hidden: HashSet<String>) -> Self {
        let mut own = self.own.clone();
        own.retain(|name| !hidden.contains(name));
        Self {
            own,
            app: self.app.clone(),
            hidden: self.hidden.union(&hidden).cloned().collect(),
        }
    }

    pub(crate) fn own_mut(&mut self) -> &mut HashSet<String> {
        &mut self.own
    }

    pub(crate) fn share(&mut self, app: Rc<HashSet<String>>) {
        self.app = app;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Done = Result<(), Box<dyn std::error::Error>>;

    fn write(root: &Path, rel: &str, contents: &str) -> std::io::Result<()> {
        let path = root.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, contents)
    }

    #[test]
    fn names_come_from_every_auto_loaded_directory() -> Done {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        write(
            root,
            "app/jobs/mail/welcome.sl",
            "def send_welcome\n  1\nend\n",
        )?;
        write(
            root,
            "app/subscribers/audit.sl",
            "class AuditSubscriber\nend\n",
        )?;
        write(root, "app/helpers/money.sl", "def euros(n)\n  n\nend\n")?;
        write(root, "app/models/broken.sl", "def broken(\n")?;
        write(
            root,
            "app/models/node_modules/x.sl",
            "def vendored\n  1\nend\n",
        )?;
        write(
            root,
            "app/features/pay/pay_spec.sl",
            "def spec_only\n  1\nend\n",
        )?;
        write(root, "config/boot.sl", "def booted\n  1\nend\n")?;
        let app = AppIndex::default().app(root);
        for name in ["send_welcome", "AuditSubscriber", "euros"] {
            assert!(app.names.contains(name), "{name}: {:?}", app.names);
        }
        for name in ["broken", "vendored", "spec_only", "booted"] {
            assert!(!app.names.contains(name), "{name}");
        }
        Ok(())
    }

    /// The point of the index: the second file of a run finds what the first
    /// one read, and a new run reads again.
    #[test]
    fn an_application_is_read_once_per_index() -> Done {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        write(root, "app/models/post.sl", "class Post < Model\nend\n")?;
        let index = AppIndex::default();
        assert!(!index.app(root).names.contains("Comment"));
        write(
            root,
            "app/models/comment.sl",
            "class Comment < Model\nend\n",
        )?;
        assert!(!index.app(root).names.contains("Comment"));
        assert!(AppIndex::default().app(root).names.contains("Comment"));
        Ok(())
    }

    #[test]
    fn hidden_names_are_gone_from_both_layers() {
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<HashSet<_>>();
        let mut names = Names::default();
        names.own_mut().extend(set(&["mine", "shared"]));
        names.share(Rc::new(set(&["shared", "theirs"])));
        assert!(["mine", "shared", "theirs"]
            .iter()
            .all(|n| names.contains(n)));
        let rest = names.without(set(&["shared"]));
        assert!(!rest.contains("shared"));
        assert!(rest.contains("mine") && rest.contains("theirs"));
    }
}

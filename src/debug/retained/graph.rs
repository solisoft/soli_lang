//! Only reference-counted nodes are interned. Addresses stay private and
//! values keep the allocations stable for the duration of this snapshot.
use super::{Report, Upvalue, Value};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

fn identity(v: &Value) -> Option<*const ()> {
    Some(match v {
        Value::Instance(x) => Rc::as_ptr(x).cast(),
        Value::Array(x) => Rc::as_ptr(x).cast(),
        Value::Hash(x) => Rc::as_ptr(x).cast(),
        Value::VmClosure(x) => Rc::as_ptr(x).cast(),
        _ => return None,
    })
}

pub(super) fn analyze(mut nodes: Vec<Value>, sites: &[usize], report: &mut Report, http: bool) {
    if nodes.is_empty() {
        return;
    }
    let limit: usize = if http { 4096 } else { 65536 };
    let mut budget = limit * 8;
    let mut ids = HashMap::new();
    for (i, node) in nodes.iter().enumerate() {
        if let Some(key) = identity(node) {
            ids.insert(key, i);
        }
    }
    let mut edges = Vec::new();
    let mut captures = HashSet::new();
    while edges.len() < nodes.len() {
        let i = edges.len();
        let node = nodes[i].clone();
        let mut out = Vec::new();
        let mut visit = |v: &Value| -> Result<(), ()> {
            budget = budget.checked_sub(1usize).ok_or(())?;
            let Some(key) = identity(v) else {
                return Ok(());
            };
            let target = if let Some(&id) = ids.get(&key) {
                id
            } else {
                // A reference to a pre-existing worker instance does not
                // bring the worker's entire object graph into this request.
                if matches!(v, Value::Instance(_)) {
                    return Ok(());
                }
                if nodes.len() >= limit * 2 {
                    return Err(());
                }
                let id = nodes.len();
                ids.insert(key, id);
                nodes.push(v.clone());
                id
            };
            if matches!(node, Value::VmClosure(_)) && target < sites.len() {
                captures.insert((i, target));
            }
            out.push(target);
            Ok(())
        };
        let scanned = (|| match &node {
            Value::Instance(x) => x
                .try_borrow()
                // ignored: a value being written is counted as not scanned
                .map_err(|_| ())?
                .fields
                .iter()
                .try_for_each(|(_, v)| visit(v)),
            // ignored: a value being written is counted as not scanned
            Value::Array(x) => x.try_borrow().map_err(|_| ())?.iter().try_for_each(visit),
            // ignored: a value being written is counted as not scanned
            Value::Hash(x) => x.try_borrow().map_err(|_| ())?.values().try_for_each(visit),
            Value::VmClosure(x) => x.upvalues.iter().try_for_each(|cell| {
                // ignored: a value being written is counted as not scanned
                match &*cell.try_borrow().map_err(|_| ())? {
                    Upvalue::Closed(v) => visit(v),
                    Upvalue::Open(_) => Ok(()),
                }
            }),
            _ => Ok(()),
        })();
        if scanned.is_err() {
            report.skipped += 1;
        }
        edges.push(out);
    }
    let (group, sizes) = components(&edges);
    let mut marked = vec![false; nodes.len()];
    let mut todo = Vec::new();
    let mut examples = HashSet::new();
    for (i, &site) in sites.iter().enumerate() {
        let direct = edges[i].contains(&i);
        if sizes[group[i]] == 1 && !direct {
            continue;
        }
        let closure = edges[i].iter().any(|&to| captures.contains(&(to, i)));
        let s = &mut report.sites[site];
        s.direct_cycles += u64::from(direct);
        s.closure_cycles += u64::from(closure);
        s.indirect_cycles += u64::from(!direct && !closure);
        report.cyclic_instances += 1;
        marked[i] = true;
        todo.push(i);
        if !direct && !closure && examples.len() < 8 && examples.insert(group[i]) {
            let path = example(i, &edges, &group);
            let mut labels = Vec::new();
            for &id in path.iter().take(16) {
                labels.push(match &nodes[id] {
                    Value::Instance(_) => {
                        let s = &report.sites[sites[id]];
                        format!("{}#{} ({:?}:{})", s.class, id, s.file, s.line)
                    }
                    Value::Array(_) => format!("array#{id}"),
                    Value::Hash(_) => format!("hash#{id}"),
                    _ => format!("closure#{id}"),
                });
            }
            if path.len() > 16 {
                labels.push("…".into());
            }
            report.cycle_paths.push(labels);
        }
    }
    // A reference from a cycle can keep another object alive without that
    // object having any path back. Count each such descendant only once.
    while let Some(i) = todo.pop() {
        for &to in &edges[i] {
            if !marked[to] {
                marked[to] = true;
                todo.push(to);
                if let Some(&site) = sites.get(to) {
                    report.sites[site].downstream += 1;
                    report.downstream += 1;
                }
            }
        }
    }
}

// Iterative Kosaraju. Deep chains must not consume the VM worker's stack.
fn components(edges: &[Vec<usize>]) -> (Vec<usize>, Vec<usize>) {
    let n = edges.len();
    let mut reverse = vec![Vec::new(); n];
    let mut seen = vec![false; n];
    let mut order = Vec::new();
    let mut stack = Vec::new();
    for root in 0..n {
        if seen[root] {
            continue;
        }
        seen[root] = true;
        stack.push((root, 0));
        while let Some((i, next)) = stack.pop() {
            if let Some(&to) = edges[i].get(next) {
                reverse[to].push(i);
                stack.push((i, next + 1));
                if !seen[to] {
                    seen[to] = true;
                    stack.push((to, 0));
                }
            } else {
                order.push(i);
            }
        }
    }
    let mut group = vec![usize::MAX; n];
    let mut sizes = Vec::new();
    let mut todo = Vec::new();
    for root in order.into_iter().rev() {
        if group[root] != usize::MAX {
            continue;
        }
        let id = sizes.len();
        group[root] = id;
        todo.push(root);
        let mut size = 0;
        while let Some(i) = todo.pop() {
            size += 1;
            for &to in &reverse[i] {
                if group[to] == usize::MAX {
                    group[to] = id;
                    todo.push(to);
                }
            }
        }
        sizes.push(size);
    }
    (group, sizes)
}

// A shortest real path back to this instance within its component.
fn example(root: usize, edges: &[Vec<usize>], group: &[usize]) -> Vec<usize> {
    let mut parent = vec![usize::MAX; edges.len()];
    let mut queue = std::collections::VecDeque::from([root]);
    while let Some(i) = queue.pop_front() {
        for &to in &edges[i] {
            if to == root {
                let mut path = vec![root, i];
                while let Some(&last) = path.last() {
                    if last == root {
                        break;
                    }
                    path.push(parent[last]);
                }
                path.reverse();
                return path;
            }
            if group[to] == group[root] && parent[to] == usize::MAX {
                parent[to] = i;
                queue.push_back(to);
            }
        }
    }
    Vec::new()
}

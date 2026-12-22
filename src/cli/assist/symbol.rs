//! Read-only lookup in a project source. CLI coordinates count Unicode scalars from one.
use super::*;

pub(super) fn run(args: &[&str]) -> Result<Value> {
    let (path, line, column, rename) = match args {
        [file, line, column] => (*file, *line, *column, None),
        [file, line, column, "--rename", name] => (*file, *line, *column, Some(*name)),
        _ => return Err("expected_file_line_column"),
    };
    let path = source_path(path)?;
    if !path.ends_with(".sl")
        || Path::new(path)
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err("invalid_path");
    }
    if Path::new(path).ancestors().any(Path::is_symlink) {
        return Err("linked_source");
    }
    if !Path::new(path).is_file() {
        return Err("source_not_found");
    }
    let source = std::fs::read_to_string(path).map_err(redact("invalid_source"))?;
    let coordinate = |s: &str| {
        s.parse::<usize>()
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or("invalid_position")
    };
    let line = coordinate(line)?;
    let column = coordinate(column)?;
    let mut starts = vec![0];
    starts.extend(source.match_indices('\n').map(|(i, _)| i + 1));
    let offset = *starts.get(line).ok_or("invalid_position")?;
    let text = source[offset..].lines().next().ok_or("invalid_position")?;
    let offset = offset + text.char_indices().nth(column).ok_or("invalid_position")?.0;
    let index = solilang::bindings::Index::parse(&source).ok_or("invalid_source")?;
    let binding = index.containing(offset).ok_or("unresolved_binding")?;
    let position = |pos: usize| {
        let line = starts.partition_point(|&start| start <= pos);
        json!({"line":line,"column":source[starts[line-1]..pos].chars().count()+1,"byte":pos})
    };
    let mut report = json!({"schema":1,"scope":"symbol","status":"ok","exit":0,"file":path,
        "name":binding.name,"kind":binding.kind,"declaration":position(binding.declaration),
        "occurrences":binding.occurrences.iter().copied().map(position).collect::<Vec<_>>()});
    if let Some(name) = rename {
        if !index.can_rename(&source, binding.declaration, name) {
            return Err("unsafe_rename");
        }
        report["rename"] = json!({"name":name,"dry_run":true});
    }
    Ok(report)
}

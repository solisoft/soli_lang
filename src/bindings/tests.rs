use super::Index;

fn check(source: &str, groups: &[&[usize]]) {
    let index = Index::parse(source).expect("fixture should parse");
    let offsets: Vec<_> = source.match_indices("count").map(|(i, _)| i).collect();
    for group in groups {
        let expected: Vec<_> = group.iter().map(|&i| offsets[i]).collect();
        for &offset in &expected {
            let binding = index.at(offset).expect(source);
            assert_eq!(binding.occurrences, expected, "{source}");
            assert!(index.can_rename(source, offset, "quantity"), "{source}");
        }
    }
}

#[test]
fn nested_bindings_do_not_leak() {
    check(
        "def f(count)\n  for count in values\n    print(count)\n  end\n  return count\nend",
        &[&[0, 3], &[1, 2]],
    );
    check(
        "def f(count)\n  return [count + 1 for count in count]\nend",
        &[&[0, 3], &[1, 2]],
    );
    check("def f(count)\n  try\n    print(count)\n  catch count\n    print(count)\n  end\n  return count\nend", &[&[0,1,4], &[2,3]]);
    check(
        "def f(count)\n  return match count { [count] => count, _ => count }\nend",
        &[&[0, 1, 4], &[2, 3]],
    );
    check(
        "def f(count)\n  values.map do |count|\n    print(count)\n  end\n  return count\nend",
        &[&[0, 3], &[1, 2]],
    );
}

#[test]
fn captured_writes_interpolations_and_fields() {
    check(
        "def f\n  get = fn() { count }\n  count = 2\n  return count\nend",
        &[&[0, 1, 2]],
    );
    check(
        r#"def f(count)
  print("😀 #{count} #{count + 1}", obj.count, count)
end"#,
        &[&[0, 1, 2, 4]],
    );
    check(
        "class Example\n  def main(count)\n    @count = count\n    return this.count\n  end\nend",
        &[&[0, 2]],
    );
}

#[test]
fn direct_calls_link_labels_and_values_independently() {
    check("def f(count)\n  return count\nend\ndef g(count)\n  return f(count: count)\nend\ng(count: 2)", &[&[0,1,3], &[2,4,5]]);
}

#[test]
fn block_reference_and_synthetic_parameter() {
    check(
        "def f(count)\n  values.map(&:to_s)\n  return values.map(&count)\nend",
        &[&[0, 1]],
    );
}

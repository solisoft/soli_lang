use super::*;

fn read_all(files: &[(&str, &str)]) -> Report {
    let parsed = files.iter().map(|(name, source)| {
        let program = crate::parse(source).unwrap_or_else(|e| panic!("{name}: {e}"));
        (name.to_string(), program)
    });
    read(&parsed.collect::<Vec<_>>())
}

fn read_one(source: &str) -> Report {
    read_all(&[("app/services/one.sl", source)])
}

fn advice<'r>(report: &'r Report, name: &str) -> &'r Advice {
    let mut found = report.advice.iter().filter(|a| a.name == name);
    match (found.next(), found.next()) {
        (Some(one), None) => one,
        (None, _) => panic!("nothing on {name}: {report:#?}"),
        _ => panic!("several on {name}: {report:#?}"),
    }
}

fn stays<'r>(report: &'r Report, name: &str) -> &'r str {
    let found = report.stays.iter().find(|s| s.name == name);
    let found = found.unwrap_or_else(|| panic!("{name} does not stay: {report:#?}"));
    &found.why
}

const NEAREST: &str = r#"
class Rows
  static def nearest(rows, target: Array<Float>)
    best = 0
    least = 1000000.0
    for row, i in rows
      total = 0.0
      for value, k in row
        gap = value - target[k]
        total += gap * gap
      end
      if total < least
        least = total
        best = i
      end
    end
    best
  end
end
"#;

#[test]
fn a_loop_in_a_loop_over_text_is_strong() {
    let report = read_one(
        "def worst(text: String, width: Int)\n  most = 0\n  for start in 0...text.length\n    \
         total = 0\n    for k in 0...width\n      total += text[start].ord * k\n    end\n    \
         most = total if total > most\n  end\n  most\nend\n",
    );
    let found = advice(&report, "worst");
    assert_eq!((found.way, found.strength), (Way::Zeus, Strength::Strong));
    assert_eq!(
        found.signature,
        "def worst(text: String, width: Int) -> Int"
    );
    assert_eq!(found.line, 1);
    assert_eq!(found.loop_line, None);
    assert!(found.why.starts_with("2 loops"), "{}", found.why);
}

#[test]
fn rows_have_to_be_one_array() {
    let report = read_one(NEAREST);
    let found = advice(&report, "Rows.nearest");
    assert_eq!(found.strength, Strength::Maybe);
    let notes = found.notes.join("\n");
    assert!(notes.contains("`rows` crosses as one array"), "{notes}");
}

#[test]
fn what_zeus_does_not_have_keeps_a_function_in_soli() {
    let inside = |line: &str| {
        let source = format!(
            "def work(rows: Array<Int>)\n  total = 0\n  for a in rows\n    for b in rows\n      \
             total += a * b\n      {line}\n    end\n  end\n  total\nend\n"
        );
        stays(&read_one(&source), "work").to_string()
    };
    assert_eq!(inside("print(a)"), "calls `print`");
    assert_eq!(
        inside("total += DateTime.utc.to_unix"),
        "calls `DateTime.utc`"
    );
    // Written as constants are, and not one of the application.
    assert_eq!(
        inside("total += HTTP.get(\"/\").length"),
        "calls `HTTP.get`"
    );
    assert_eq!(inside("total += KV.get(\"n\").length"), "calls `KV.get`");
}

#[test]
fn the_part_without_soli_is_suggested_alone() {
    let report = read_one(
        "def page(numbers: Array<Int>)\n  print(\"start\")\n  total = 0\n  for a in numbers\n    \
         for b in numbers\n      total += a * b % 7\n    end\n  end\n  print(total)\nend\n",
    );
    let found = advice(&report, "page");
    assert_eq!(found.loop_line, Some(4));
    assert!(found.signature.starts_with("def page_loop("), "{found:?}");
    assert!(found.signature.ends_with("-> Int"), "{found:?}");
}

#[test]
fn a_call_inside_a_text_has_the_line_of_the_text() {
    let report = read_one(
        "def lines(names: Array<String>)\n  names.map do |name|\n    \
         \"#{name};#{DateTime.utc.to_iso}\"\n  end\nend\n",
    );
    let stay = report.stays.iter().find(|stay| stay.name == "lines");
    assert_eq!(stay.map(|stay| stay.at), Some(3), "{report:#?}");
}

#[test]
fn a_function_without_a_loop_stays() {
    let report = read_one("def double(x: Int)\n  [x * 2].length\nend\n");
    assert_eq!(stays(&report, "double"), "has no loop");
    assert!(report.advice.is_empty(), "{report:#?}");
}

#[test]
fn a_short_list_written_in_the_code_is_not_a_loop_to_speed_up() {
    let report = read_one(
        "def slug(text: String)\n  out = text\n  for pair in [\"a\", \"b\", \"c\"]\n    \
         for other in [\"d\", \"e\"]\n      out = out.replace(pair, other)\n    end\n  end\n  \
         out\nend\n",
    );
    assert!(report.advice.is_empty(), "{report:#?}");
}

#[test]
fn a_constant_of_the_class_is_not_an_object() {
    let report = read_one(
        "class Table\n  const SIZES = [1, 2, 3, 5, 8, 13, 21, 34, 55, 89]\n\n  \
         static def sum(text: String)\n    total = 0\n    for i in 0...text.length\n      \
         for k in 0...SIZES.length\n        total += SIZES[k] * text[i].ord\n      end\n    \
         end\n    total\n  end\nend\n",
    );
    let found = advice(&report, "Table.sum");
    assert_eq!(found.signature, "def sum(text: String) -> Int");
}

#[test]
fn a_function_that_calls_itself_twice_multiplies() {
    let report = read_one(
        "def paths(text: String, at: Int)\n  return 1 if at >= text.length\n\n  \
         paths(text, at + 1) + paths(text, at + 2)\nend\n",
    );
    let found = advice(&report, "paths");
    assert_eq!(found.strength, Strength::Strong);
    assert!(found.why.starts_with("calls itself more than once"));

    // One call or the other, never both: this is a loop.
    let report = read_one(
        "def last(text: String, at: Int)\n  if at % 2 == 0\n    last(text, at + 1)\n  else\n    \
         last(text, at + 3)\n  end\nend\n",
    );
    assert_eq!(stays(&report, "last"), "has no loop");
}

#[test]
fn types_are_enough_for_numbers_alone() {
    let body = "\n  total = 0\n  for i in 0...n\n    for k in 0...n\n      \
                total += (i * k + 3) % 7\n    end\n  end\n  total\nend\n";
    let report = read_one(&format!("def grid(n){body}"));
    let found = advice(&report, "grid");
    assert_eq!(found.way, Way::Types);
    assert_eq!(found.signature, "def grid(n: Int) -> Int");
    assert_eq!(found.to_write, ["n: Int", "-> Int"]);
    assert!(found.notes.is_empty(), "the bounds of a range: {found:?}");

    // With them, there is nothing left to say.
    let report = read_one(&format!("def grid(n: Int) -> Int{body}"));
    assert_eq!(report.kernels[0].signature, "def grid(n: Int) -> Int");
    assert!(report.advice.is_empty(), "{report:#?}");
    assert!(report.stays.iter().all(|stay| stay.name != "grid"));
}

#[test]
fn types_are_worth_it_for_a_light_loop() {
    let report = read_one(
        "class Stats\n  static def total(xs: Array<Int>, from)\n    sum = 0\n    \
         for i in from...xs.length\n      sum += xs[i]\n    end\n    sum\n  end\n\n  \
         static def double(x)\n    x * 2\n  end\nend\n",
    );
    let found = advice(&report, "Stats.total");
    assert_eq!((found.way, found.strength), (Way::Types, Strength::Maybe));
    assert_eq!(
        found.signature,
        "static def total(xs: Int[], from: Int) -> Int"
    );
    // The type that is written already is not one to write.
    assert_eq!(found.to_write, ["from: Int", "-> Int"]);
    // A call costs more than what the types of this one would save.
    assert_eq!(stays(&report, "Stats.double"), "has no loop");
}

#[test]
fn a_type_that_is_a_guess_is_said() {
    let report = read_one(
        "def highest(values)\n  top = 0\n  for v in values\n    top = v if v > top\n  end\n  \
         top\nend\n",
    );
    let found = advice(&report, "highest");
    assert_eq!(found.to_write, ["values: Int[]", "-> Int"]);
    assert_eq!(
        found.notes,
        [
            "`Int` is a guess for `values` and the result: write `Float` if there can be \
             decimals. Soli checks the result: one with decimals would raise."
        ]
    );
}

#[test]
fn the_functions_it_calls_are_to_type_with_it() {
    let report = read_one(
        "def pair(bytes, at)\n  bytes[at] * 256 + bytes[at + 1]\nend\n\n\
         def add_up(bytes, n: Int) -> Int\n  total = 0\n  for i in 0...n\n    \
         total += pair(bytes, i * 2)\n  end\n  total\nend\n",
    );
    let found = advice(&report, "add_up");
    assert_eq!(found.way, Way::Types);
    assert_eq!(found.to_write, ["bytes: Int[]"]);
    let others: Vec<&str> = found.others.iter().map(|other| &*other.text).collect();
    assert_eq!(others, ["def pair(bytes: Int[], at: Int) -> Int"]);
    assert_eq!(report.advice.len(), 1, "{report:#?}");
}

#[test]
fn a_result_that_can_be_nil_has_no_type_to_write() {
    let report = read_one(
        "def spot(xs: Array<Int>, x: Int)\n  for i in 0...xs.length\n    \
         return i if xs[i] == x\n  end\n  nil\nend\n",
    );
    assert!(
        report.advice.iter().all(|a| a.way == Way::Zeus),
        "`-> Int` would raise on nil: {report:#?}"
    );
}

#[test]
fn what_types_do_not_solve_is_said() {
    let report = read_one(
        "def norm(a: Array<Float>, n: Int) -> Float\n  total = 0.0\n  for i in 0...n\n    \
         for k in 0...n\n      total += a[i] * a[k] * i\n    end\n  end\n  \
         Math.sqrt(total)\nend\n",
    );
    let notes = advice(&report, "norm").notes.join("\n");
    assert!(
        notes.contains("Types are not enough for Soli to compile it: it calls"),
        "{notes}"
    );
}

#[test]
fn a_function_goes_with_those_that_it_calls() {
    let first = "class Sum\n  static def of(text: String)\n    total = 0\n    \
                 for i in 0...text.length\n      for k in 0...text.length\n        \
                 total += Mix.up(text[i].ord, k)\n      end\n    end\n    total\n  end\nend\n";
    let second = "class Mix\n  static def up(a, b)\n    out = 0\n    \
                  for bit in 0...a\n      out += bit * b % 2 + a / 3\n    end\n    out\n  end\nend\n";
    let report = read_all(&[
        ("app/services/sum.sl", first),
        ("app/services/mix.sl", second),
    ]);
    let found = advice(&report, "Sum.of");
    let with: Vec<_> = found.with.iter().map(|p| (&*p.file, &*p.name)).collect();
    assert_eq!(with, [("app/services/mix.sl", "Mix.up")]);
    assert!(found.why.starts_with("3 loops"), "{}", found.why);
}

#[test]
fn a_report_on_a_file_keeps_what_goes_with_it() {
    let mix = "class Mix\n  static def up(hash: Int, byte: Int)\n    for i in 0...9\n      \
               hash = hash * 31 % 65521 + byte\n    end\n    hash\n  end\nend\n";
    let sum = "def sum_of(text: String)\n  hash = 7\n  for i in 0...text.length\n    \
               for k in 0...9\n      hash = Mix.up(hash, text[i].ord + k)\n    end\n  end\n  \
               hash\nend\n\ndef now\n  DateTime.utc\nend\n";
    let files = [("app/mix.sl", mix), ("app/mix.sl.old/sum.sl", sum)];
    for (path, kept, others) in [
        // `sum_of` takes `Mix.up` along, so a change of `Mix.up` concerns it.
        ("app/mix.sl", 1, 0),
        ("app/mix.sl.old/", 1, 1),
        ("app\\mix.sl.old", 1, 1),
        ("app/mi", 0, 0),
    ] {
        let mut report = read_all(&files);
        report.only(path);
        let sums = report.advice.iter().filter(|a| a.name == "sum_of").count();
        let now = report.stays.iter().filter(|s| s.name == "now").count();
        assert_eq!((sums, now), (kept, others), "{path}: {report:#?}");
    }
}

#[test]
fn a_zeus_block_is_not_suggested_again() {
    let report = read_one(
        "Codec = @zeus{\n  def size(text: String) -> Int\n    text.length\n  end\n}\n\n\
         def size_of(text: String)\n  Codec.size(text)\nend\n",
    );
    assert_eq!(report.zeus, 1);
    assert!(report.advice.is_empty(), "{report:#?}");
}

#[test]
fn a_file_that_does_not_parse_is_said() -> Result<(), std::io::Error> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir_all(dir.path().join("app/services"))?;
    std::fs::create_dir_all(dir.path().join("app/models"))?;
    std::fs::write(dir.path().join("app/models/bad.sl"), "def (\n")?;
    std::fs::write(dir.path().join("app/services/rows.sl"), NEAREST)?;
    std::fs::write(dir.path().join("app/services/rows_spec.sl"), NEAREST)?;
    let report = of(dir.path());
    assert_eq!(report.functions, 1, "a spec is not read: {report:#?}");
    assert_eq!(advice(&report, "Rows.nearest").file, "app/services/rows.sl");
    assert_eq!(report.unread.len(), 1);
    assert!(report.unread[0].starts_with("app/models/bad.sl: "));
    Ok(())
}

#[test]
fn the_time_of_a_function_holds_that_of_those_that_go_with_it() {
    let mut report = read_all(&[
        (
            "app/a.sl",
            "def first(text: String)\n  total = 0\n  for i in 0...text.length\n    \
             for k in 0...9\n      total += turn(text[i].ord, k)\n    end\n  end\n  total\nend\n\n\
             def turn(a, b)\n  a * b % 3\nend\n",
        ),
        ("app/b.sl", NEAREST),
    ]);
    let mut times = Times::in_ms();
    times.add("app/a.sl", 1, 2.0, 1);
    times.add("/home/me/shop/app/a.sl", 11, 4.0, 90);
    // As Windows writes it.
    times.add("C:\\shop\\app\\b.sl", 3, 1.0, 5);
    times.add_elsewhere(1.0);
    report.add_times(&times);

    let first = &report.advice[0];
    assert_eq!(first.name, "first");
    assert_eq!(
        first.time,
        Some(Time {
            share: 0.75,
            ms: Some(6.0),
            calls: Some(1)
        })
    );
    let other = advice(&report, "Rows.nearest").time;
    assert_eq!(other.map(|time| time.share), Some(0.125));
}

#[test]
fn a_profile_gives_the_part_of_each_function() {
    let folded = "main (app.sl:1);burn (lib/hot.sl:4) 60\n\
                  main (app.sl:1);burn (lib/hot.sl:4);<anonymous> (lib/hot.sl:6) 20\n\
                  main (app.sl:1) 10\n\n\
                  [gc] 10\n";
    let times = Times::from_folded(folded).expect("a profile");
    let burn = times.of("hot.sl", 4).expect("its time");
    assert_eq!((burn.share, burn.ms, burn.calls), (0.8, None, None));
    assert_eq!(times.of("app.sl", 1).map(|time| time.share), Some(0.1));
    // `hot.sl` is a file, not the end of a name.
    assert!(times.of("ot.sl", 4).is_none());

    let error = Times::from_folded("a (x.sl:1) 3\nnot a profile\n");
    assert_eq!(
        error.err().as_deref(),
        Some("line 2 is not a stack and a number")
    );
}

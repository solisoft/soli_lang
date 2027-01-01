//! `soli zeus suggest`: what `zeus_advice` found, for a terminal or as JSON.

use std::path::Path;
use std::process;

use solilang::zeus_advice::{self, Advice, Report, Stay, Strength, Time, Times, Way};

pub fn suggest(path: &str, profile: Option<&str>, all: bool, json: bool) {
    let root = Path::new(path);
    if !root.exists() {
        eprintln!("zeus suggest: no such file or folder: {path}");
        process::exit(66);
    }
    let mut report = zeus_advice::of(root);
    if let Some(file) = profile {
        let text = std::fs::read_to_string(file).map_err(|e| e.to_string());
        match text.and_then(|text| Times::from_folded(&text)) {
            Ok(times) => report.add_times(&times),
            Err(e) => {
                eprintln!("zeus suggest: cannot read the profile {file}: {e}");
                process::exit(66);
            }
        }
    }
    let found = report.advice.len();
    if !all {
        // Types cost nothing to write.
        let is_first =
            |a: &Advice| a.way == Way::Types || a.strength == Strength::Strong || is_slow(a.time);
        report.advice.retain(is_first);
        // With a profile, where the time goes is worth saying either way.
        report.stays.retain(|stay| is_slow(stay.time));
        report.stays.truncate(5);
    }
    let left_out = found - report.advice.len();
    if json {
        let report = serde_json::to_string_pretty(&report).unwrap_or_default();
        println!("{report}");
    } else {
        print(&report, profile.is_some(), all, left_out);
    }
}

fn is_slow(time: Option<Time>) -> bool {
    time.is_some_and(|time| time.share >= 0.05)
}

/// A signature with the types that it does not have yet marked.
fn marked(signature: &str, to_write: &[String]) -> String {
    let (mut text, mut rest) = (String::new(), signature);
    for missing in to_write {
        if let Some((before, after)) = rest.split_once(missing.as_str()) {
            text += &format!("{before}\x1b[0;1;33m{missing}\x1b[0;36m");
            rest = after;
        }
    }
    format!("\x1b[36m{text}{rest}\x1b[0m")
}

fn print(report: &Report, measured: bool, all: bool, left_out: usize) {
    let bold = |text: &str| format!("\x1b[1m{text}\x1b[0m");
    let dim = |text: &str| format!("\x1b[2m{text}\x1b[0m");
    let share = |time: Option<Time>| match time {
        Some(time) => format!("  {:.1} % of the time", 100.0 * time.share),
        None if measured => "  not in the profile".to_string(),
        None => String::new(),
    };
    for (way, title) in [
        (Way::Zeus, "Worth writing in Zeus"),
        (
            Way::Types,
            "Write their types, and Soli compiles them without Zeus",
        ),
    ] {
        let found: Vec<_> = report.advice.iter().filter(|a| a.way == way).collect();
        if found.is_empty() {
            continue;
        }
        println!("{}\n", bold(title));
        for advice in found {
            let place = format!(
                "{}:{}",
                advice.file,
                advice.loop_line.unwrap_or(advice.line)
            );
            let part = advice.loop_line.map_or("", |_| ", this loop only");
            let maybe = match (way, advice.strength) {
                (Way::Zeus, Strength::Maybe) => ", to measure first",
                _ => "",
            };
            println!("  {}  {place}{}", bold(&advice.name), share(advice.time));
            println!("    {}{part}{maybe}", advice.why);
            println!("    {}", marked(&advice.signature, &advice.to_write));
            for other in &advice.others {
                println!("    {}", marked(&other.text, &other.to_write));
            }
            if !advice.with.is_empty() {
                let names: Vec<&str> = advice.with.iter().map(|part| part.name.as_str()).collect();
                println!("    {}", dim(&format!("With it: {}.", names.join(", "))));
            }
            for note in &advice.notes {
                println!("    {}", dim(note));
            }
            println!();
        }
    }
    if all && !report.kernels.is_empty() {
        println!("{}\n", bold("Compiled by Soli, thanks to their types"));
        for kernel in &report.kernels {
            let place = format!("{}:{}", kernel.file, kernel.line);
            println!("  {}  {place}", kernel.name);
            println!("    {}", dim(&kernel.signature));
        }
        println!();
    }
    // Most functions have no loop, and there is nothing to say of them.
    let has_a_word = |stay: &&Stay| stay.time.is_some() || stay.why != "has no loop";
    let stays: Vec<&Stay> = report.stays.iter().filter(has_a_word).collect();
    if !stays.is_empty() {
        println!("{}\n", bold("Stays in Soli"));
        for stay in stays {
            let place = format!("{}:{}", stay.file, stay.line);
            println!("  {}  {place}{}", stay.name, share(stay.time));
            println!("    {}", dim(&format!("line {}: {}", stay.at, stay.why)));
        }
        println!();
    }
    for error in &report.unread {
        eprintln!("not read: {error}");
    }
    let count = |way| report.advice.iter().filter(|a| a.way == way).count();
    println!(
        "{} functions read: {} for Zeus, {} that types are enough for, {} compiled already.",
        report.functions,
        count(Way::Zeus),
        count(Way::Types),
        report.kernels.len()
    );
    if left_out > 0 {
        println!("{left_out} more have one loop only, or hashes to turn into structs: --all.");
    }
    if !report.advice.is_empty() && !measured {
        println!(
            "The code does not say how many times a loop turns. Measure: soli app.sl --profile, \
             then soli zeus suggest --profile soli-profile.folded, or /__soli/zeus under --dev."
        );
    }
}

//! How long functions take, from a profile or from the requests of `--dev`.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

/// What a function took, without the functions, the queries and the requests
/// that it called.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Time {
    /// Its part of all that was measured, from 0 to 1.
    pub share: f64,
    pub ms: Option<f64>,
    pub calls: Option<u64>,
}

/// The time of functions, by the line of their `def`.
#[derive(Debug, Default)]
pub struct Times {
    by_line: HashMap<u32, BTreeMap<String, (f64, u64)>>,
    total: f64,
    /// What an amount is worth in milliseconds, when that is known.
    in_ms: Option<f64>,
}

impl Times {
    pub fn in_ms() -> Self {
        Times {
            in_ms: Some(1.0),
            ..Times::default()
        }
    }

    pub fn add(&mut self, file: &str, line: u32, amount: f64, calls: u64) {
        let here = self.by_line.entry(line).or_default();
        let time = here.entry(super::with_slashes(file)).or_default();
        *time = (time.0 + amount, time.1 + calls);
        self.total += amount;
    }

    /// Time that no function of the application took.
    pub fn add_elsewhere(&mut self, amount: f64) {
        self.total += amount;
    }

    pub fn of(&self, file: &str, line: u32) -> Option<Time> {
        // A profile may say the whole path, or be made from another folder.
        let same = |path: &str| {
            path.strip_suffix(file)
                .or_else(|| file.strip_suffix(path))
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
        };
        let here = self.by_line.get(&line)?;
        let (_, &(amount, calls)) = here.iter().find(|(path, _)| same(path))?;
        Some(Time {
            share: if self.total > 0.0 {
                amount / self.total
            } else {
                0.0
            },
            ms: self.in_ms.map(|ms| amount * ms),
            calls: (calls > 0).then_some(calls),
        })
    }

    /// From the folded stacks that `--profile` writes: `a (file:1);b (file:2) 12`.
    pub fn from_folded(text: &str) -> Result<Times, String> {
        let mut times = Times::default();
        for (i, line) in text
            .lines()
            .enumerate()
            .filter(|(_, l)| !l.trim().is_empty())
        {
            let (stack, amount) = line
                .rsplit_once(' ')
                .and_then(|(stack, n)| Some((stack, n.parse::<f64>().ok()?)))
                .ok_or_else(|| format!("line {} is not a stack and a number", i + 1))?;
            // A block is a part of the function that holds it.
            let mut frames = stack.rsplit(';');
            let place = frames
                .find(|frame| !frame.starts_with("<anonymous>"))
                .and_then(|frame| {
                    frame
                        .strip_suffix(')')?
                        .rsplit_once(" (")?
                        .1
                        .rsplit_once(':')
                })
                .and_then(|(file, line)| Some((file, line.parse().ok()?)));
            match place {
                Some((file, line)) => times.add(file, line, amount, 0),
                None => times.add_elsewhere(amount),
            }
        }
        Ok(times)
    }
}

//! What one function gives once read: the part of it to write in Zeus, or what
//! keeps it in Soli.

use std::collections::{BTreeSet, HashSet};

use super::kernels::Typed;
use super::scan::{self, Scan, Stop};
use super::types::{Crossing, Ty};
use super::{Advice, Def, Part, Signature, Strength, Way};

/// Below this, a turn of a single loop costs less than what Zeus would save.
const ENOUGH_IN_A_TURN: u32 = 8;

/// What one reading of a function gives.
pub struct Findings<'s, 'a, 'p> {
    def: Def<'p>,
    scan: &'s Scan<'a, 'p>,
    inside: Vec<Vec<usize>>,
    pub advice: Vec<Advice>,
    /// Why a part that has nothing against it cannot go to Zeus.
    refused: Option<Stop>,
}

/// What goes in and out of a part of the code.
#[derive(Default)]
struct Ends<'s> {
    takes: Vec<&'s scan::Var>,
    gives: Vec<&'s scan::Var>,
}

impl<'s, 'a, 'p> Findings<'s, 'a, 'p> {
    pub fn new(def: Def<'p>, scan: &'s Scan<'a, 'p>) -> Self {
        let mut inside = vec![Vec::new(); scan.regions.len()];
        for (i, region) in scan.regions.iter().enumerate() {
            if let Some(parent) = region.parent {
                inside[parent].push(i);
            }
        }
        Findings {
            def,
            scan,
            inside,
            advice: Vec::new(),
            refused: None,
        }
    }

    /// The loops, one inside another, from this region on.
    pub fn depth(&self, at: usize) -> u32 {
        let region = &self.scan.regions[at];
        let inside = self.inside[at].iter().map(|&i| self.depth(i)).max();
        u32::from(region.turns) + inside.unwrap_or(0).max(region.called)
    }

    fn work(&self, at: usize) -> u64 {
        let region = &self.scan.regions[at];
        let own = region.numbers + region.texts + region.others;
        let own = u64::from(own) * 10u64.pow(region.called.min(6));
        let inside: u64 = self.inside[at].iter().map(|&i| self.work(i)).sum();
        let turns = if region.turns { 10 } else { 3 };
        own.saturating_add(inside).saturating_mul(turns)
    }

    fn all(&self, at: usize) -> Vec<usize> {
        let mut found = vec![at];
        let mut next = 0;
        while let Some(&i) = found.get(next) {
            found.extend(&self.inside[i]);
            next += 1;
        }
        found
    }

    /// What the busiest loop does in a turn, with the short loops inside it:
    /// operations on numbers, on texts, on the rest.
    fn turn(&self, at: usize) -> [u32; 3] {
        let loops = self.all(at).into_iter();
        let loops = loops.filter(|&i| self.scan.regions[i].turns);
        let turns = loops.map(|i| self.once(i));
        turns
            .max_by_key(|turn| turn.iter().sum::<u32>())
            .unwrap_or_else(|| self.once(at))
    }

    fn once(&self, at: usize) -> [u32; 3] {
        let region = &self.scan.regions[at];
        let mut total = [region.numbers, region.texts, region.others];
        for &i in &self.inside[at] {
            if !self.scan.regions[i].turns {
                let inside = self.once(i);
                total = std::array::from_fn(|k| total[k] + 3 * inside[k]);
            }
        }
        total
    }

    fn strength(&self, at: usize) -> Option<Strength> {
        if at == 0 && self.scan.itself >= 2 {
            return Some(Strength::Strong);
        }
        let in_a_turn: u32 = self.turn(at).iter().sum();
        let records = || {
            let mut regions = self.all(at).into_iter();
            regions.any(|i| self.scan.regions[i].records)
        };
        match self.depth(at) {
            0 => None,
            1 => (in_a_turn >= ENOUGH_IN_A_TURN).then_some(Strength::Maybe),
            _ if records() => Some(Strength::Maybe),
            _ => Some(Strength::Strong),
        }
    }

    /// Looks for what can go to Zeus, from the whole function to the loops in
    /// it: the largest part that holds nothing of Soli.
    pub fn look(&mut self, at: usize) {
        let whole = self.def.is_top_level && at == 0;
        let clear = self.all(at).into_iter().all(|i| {
            let region = &self.scan.regions[i];
            region.stops.is_empty()
        });
        if clear && !whole {
            let Some(strength) = self.strength(at) else {
                return;
            };
            match self.suggestion(at, strength) {
                Ok(advice) => {
                    self.advice.push(advice);
                    return;
                }
                Err(stop) => {
                    self.refused.get_or_insert(stop);
                }
            }
        }
        for i in self.inside[at].clone() {
            self.look(i);
        }
    }

    /// What a loop goes through, when it is not a variable.
    fn items(&self, at: usize) -> Option<Ty> {
        let item = self.scan.regions[at].item?;
        Some(Ty::list(self.scan.vars[item].ty.clone()))
    }

    fn ends(&self, at: usize) -> Ends<'s> {
        let regions: HashSet<usize> = self.all(at).into_iter().collect();
        let (mut reads, mut writes) = (BTreeSet::new(), BTreeSet::new());
        for &i in &regions {
            reads.extend(&self.scan.regions[i].reads);
            writes.extend(&self.scan.regions[i].writes);
        }
        let vars = &self.scan.vars;
        let outside = |&&id: &&usize| match vars[id].made_in {
            Some(region) => !regions.contains(&region),
            None => true,
        };
        let params = self.def.params.len();
        let whole = at == 0;
        // A constant is written again in the block.
        reads.retain(|&id: &usize| !scan::is_constant(&vars[id].name));
        let takes = if whole {
            // Its parameters in their order, then what it finds elsewhere.
            let found = reads.iter().filter(outside).filter(|&&id| id >= params);
            (0..params).chain(found.copied()).collect()
        } else {
            let found = reads.iter().filter(outside);
            found.copied().collect::<Vec<usize>>()
        };
        // A parameter that is a number or a text is the function's own.
        let seen = |id: &usize| {
            !whole || *id >= params || matches!(vars[*id].ty, Ty::List(_) | Ty::Unknown)
        };
        let gives = writes.iter().filter(outside).copied().filter(seen);
        Ends {
            takes: takes.into_iter().map(|id| &vars[id]).collect(),
            gives: gives.map(|id| &vars[id]).collect(),
        }
    }

    fn suggestion(&self, at: usize, mut strength: Strength) -> Result<Advice, Stop> {
        let whole = at == 0;
        let depth = self.depth(at);
        let line = self.scan.regions[at].line;
        let ends = self.ends(at);
        let mut notes = Vec::new();
        let mut unknown = Vec::new();

        let mut shape = |name: &str, ty: &Ty| match ty.crossing() {
            Crossing::Yes => Ok(()),
            Crossing::Reshaped(how) => {
                strength = Strength::Maybe;
                let said = format!("{name} crosses {how}.");
                if !notes.contains(&said) {
                    notes.push(said);
                }
                Ok(())
            }
            Crossing::No(what) => Err(Stop {
                line,
                why: format!("{name} {what}, which does not cross"),
            }),
        };
        if ends.takes.is_empty() && self.items(at).is_none() {
            return Err(Stop {
                line,
                why: "takes nothing, so it always gives the same: keep its result".into(),
            });
        }
        if let Some(items) = self.items(at) {
            shape("What it goes through", &items)?;
        }
        if !whole {
            shape("Its result", &self.scan.regions[at].gives)?;
        }
        for var in ends.takes.iter().chain(&ends.gives) {
            shape(&format!("`{}`", var.name), &var.ty)?;
            if var.ty == Ty::Unknown {
                unknown.push(format!("`{}`", var.name));
            }
        }
        if whole {
            shape("Its result", &self.scan.gives)?;
        }

        // An array is given back in place, a number in the result.
        let mut results: Vec<&scan::Var> = ends.gives.clone();
        results.retain(|var| !matches!(var.ty, Ty::List(_)) || !ends.takes_it(var));
        let given = &self.scan.regions[at].gives;
        let result = match (whole, results.as_slice()) {
            (true, _) => &self.scan.gives,
            (false, [one]) if *given == Ty::Unknown => &one.ty,
            (false, _) if *given == Ty::Unknown => &Ty::Nil,
            (false, _) => given,
        };
        let changed = results.iter().map(|var| format!("`{}`", var.name));
        let changed: Vec<String> = changed.collect();
        if !changed.is_empty() && (whole || changed.len() > 1) {
            notes.push(format!(
                "It changes {}: give the new values back, and set them in Soli.",
                in_words(&changed)
            ));
        }
        unknown.sort();
        unknown.dedup();
        if !unknown.is_empty() {
            notes.push(format!(
                "The code does not tell what {} {}.",
                in_words(&unknown),
                if unknown.len() > 1 { "hold" } else { "holds" }
            ));
        }
        let numbers = ends.takes.iter().filter(|var| var.ty.is_any_number());
        let mut numbers: Vec<String> = numbers.map(|var| format!("`{}`", var.name)).collect();
        if result.is_any_number() {
            numbers.push("the result".into());
        }
        if !numbers.is_empty() {
            notes.push(format!(
                "`Int` is a guess for {}: write `Float` if there can be decimals.",
                in_words(&numbers)
            ));
        }
        if whole && self.scan.gives_nil && !matches!(self.scan.gives, Ty::Nil | Ty::Unknown) {
            notes.push("It can give `nil`, which does not cross: give a value instead.".into());
        }
        let by_hand: BTreeSet<&String> = {
            let regions = self.all(at).into_iter();
            let regions = regions.flat_map(|i| &self.scan.regions[i].by_hand);
            regions.collect()
        };
        if !by_hand.is_empty() {
            let names: Vec<String> = by_hand.iter().map(|name| format!("`{name}`")).collect();
            notes.push(format!(
                "Zeus has no {}: a few lines to write.",
                in_words(&names)
            ));
        }
        let records = self.all(at).into_iter();
        if records.map(|i| &self.scan.regions[i]).any(|r| r.records) {
            notes.push("A hash with fixed keys becomes a struct.".into());
        }
        if depth == 1 && ends.takes.iter().any(|var| matches!(var.ty, Ty::List(_))) {
            notes.push("An array is copied at each call, which takes part of the gain.".into());
        }

        let name = self.def.name.trim_start_matches('_');
        let name = match whole {
            true => name.to_string(),
            false if self.def.is_top_level => "work".to_string(),
            false => format!("{}_loop", name.trim_end_matches(['?', '!'])),
        };
        let items = self.items(at).filter(|_| !whole);
        let items = items.map(|ty| format!("items: {}", ty.written()));
        let takes = ends.takes.iter().map(|var| {
            let name = var.name.trim_start_matches('@').to_lowercase();
            format!("{name}: {}", var.ty.written())
        });
        let takes = items.into_iter().chain(takes);
        let gives = match result {
            Ty::Nil => String::new(),
            ty => format!(" -> {}", ty.written()),
        };
        let signature = format!(
            "def {name}({}){gives}",
            takes.collect::<Vec<_>>().join(", ")
        );

        Ok(Advice {
            file: String::new(),
            line: self.def.line,
            name: self.def.shown(),
            way: Way::Zeus,
            strength,
            loop_line: (!whole).then_some(line),
            with: self.with(at),
            why: self.why(at),
            signature,
            to_write: Vec::new(),
            others: Vec::new(),
            notes,
            work: self.work(at),
            time: None,
        })
    }

    /// The same function with its types, which Soli compiles without Zeus.
    /// That costs nothing, so a light loop is enough.
    pub fn with_types(&self, types: &Typed) -> Option<Advice> {
        if self.depth(0) == 0 && self.scan.itself == 0 {
            return None;
        }
        let Signature { text, to_write } = types.signature(self.def);
        Some(Advice {
            file: String::new(),
            line: self.def.line,
            name: self.def.shown(),
            way: Way::Types,
            strength: self.strength(0).unwrap_or(Strength::Maybe),
            loop_line: None,
            with: self.with(0),
            why: self.why(0),
            signature: text,
            to_write,
            others: Vec::new(),
            notes: types.note().into_iter().collect(),
            work: self.work(0),
            time: None,
        })
    }

    fn with(&self, at: usize) -> Vec<Part> {
        let regions: HashSet<usize> = self.all(at).into_iter().collect();
        let calls = self.scan.calls.iter();
        let calls = calls.filter(|(region, _)| regions.contains(region));
        let together = self.scan.code.together(calls.map(|(_, def)| *def));
        let others = together.iter().filter(|def| !def.same_as(&self.def));
        others.map(|def| self.scan.code.part(def)).collect()
    }

    fn why(&self, at: usize) -> String {
        let [numbers, texts, others] = self.turn(at);
        let over = match (numbers, texts) {
            (0, 0) => "",
            (numbers, texts) if texts * 3 < numbers => " over numbers",
            (numbers, texts) if numbers * 3 < texts => " over texts",
            _ => " over numbers and texts",
        };
        let depth = self.depth(at);
        if at == 0 && self.scan.itself >= 2 {
            return "calls itself more than once, so its calls multiply".into();
        }
        match depth {
            0 => "calls itself".into(),
            1 => match numbers + texts + others {
                1 => format!("a loop{over}, one operation a turn"),
                n => format!("a loop{over}, {n} operations a turn"),
            },
            n => format!("{n} loops, one inside another,{over}"),
        }
    }

    /// What keeps the function in Soli: what stands in its innermost loop.
    pub fn stay(&self) -> Stop {
        let level = |mut at: usize| {
            let mut level = 0;
            while let Some(parent) = self.scan.regions[at].parent {
                level += u32::from(self.scan.regions[at].turns);
                at = parent;
            }
            level
        };
        let depth = self.depth(0);
        let stopped = (0..self.scan.regions.len())
            .filter(|&i| !self.scan.regions[i].stops.is_empty())
            .max_by_key(|&i| (level(i), std::cmp::Reverse(i)));
        let line = self.def.line;
        let simple = |why: &str| Stop {
            line,
            why: why.to_string(),
        };
        match stopped {
            _ if depth == 0 && self.scan.itself < 2 => simple("has no loop"),
            Some(i) => self.scan.regions[i].stops[0].clone(),
            None => match &self.refused {
                Some(stop) => stop.clone(),
                None => simple("does too little in each turn of its loop"),
            },
        }
    }
}

impl Ends<'_> {
    fn takes_it(&self, var: &scan::Var) -> bool {
        self.takes.iter().any(|taken| std::ptr::eq(*taken, var))
    }
}

/// `a`, `b` and `c`.
pub fn in_words(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

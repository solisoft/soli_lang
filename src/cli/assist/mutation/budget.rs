//! One monotonic deadline shared by all phases and workers in a pass.
use super::*;

#[derive(Clone, Copy, Default)]
pub(super) struct Budget {
    pub limit: Option<Duration>,
    pub deadline: Option<Instant>,
}

pub(super) fn parse(text: &str) -> Result<Budget> {
    let ms = parse_budget_ms(text)?;
    Ok(Budget {
        limit: Some(Duration::from_millis(ms)),
        deadline: None,
    })
}

impl Budget {
    pub fn start(&mut self, start: Instant) -> Result<()> {
        if let Some(limit) = self.limit {
            self.deadline = Some(start.checked_add(limit).ok_or("invalid_budget")?);
        }
        Ok(())
    }

    pub fn expired(self) -> bool {
        self.deadline.is_some_and(|end| Instant::now() >= end)
    }

    pub fn check(self) -> Result<()> {
        if self.expired() {
            Err("budget_exhausted")
        } else {
            Ok(())
        }
    }

    pub fn annotate(self, report: &mut Value, start: Instant) {
        let Some(limit) = self.limit else {
            return;
        };
        let completed = report["killed"].as_u64().unwrap_or_default()
            + report["survived"].as_u64().unwrap_or_default();
        let pending = report["mutations"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["status"] == "planned")
            .count();
        report["budget"] = json!({"limit_ms":limit.as_millis(),"elapsed_ms":start.elapsed().as_millis(),
            "exhausted":report["reason"]=="budget_exhausted","completed":completed,"pending":pending});
    }
}

pub(super) fn exhausted(mut report: Value) -> Value {
    report["reason"] = json!("budget_exhausted");
    report["exit"] = json!(2);
    report["status"] = json!("incomplete");
    report
}

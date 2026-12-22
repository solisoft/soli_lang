//! Declarative mutation checks for CI. No source edits or arbitrary CLI arguments.
use super::*;

#[derive(Default, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(in crate::cli::assist) struct Config {
    enabled: Option<bool>,
    min_score: Option<f64>,
    limit: Option<usize>,
    jobs: Option<usize>,
    budget: Option<String>,
    cache: bool,
    resume: bool,
    changed: bool,
    base: Option<String>,
    baseline: Option<String>,
    fail_on_regression: bool,
    fail_on_new_survivors: bool,
    record: bool,
    explain: bool,
    suggest: bool,
    verify_suggestions: bool,
    verify_improvement: bool,
    optimize_suggestions: bool,
    target_score: Option<f64>,
}

const INVALID: &str = "invalid_ci_mutation";

impl Config {
    pub fn read(section: Option<&toml::Value>) -> Result<Option<Self>> {
        let Some(section) = section else {
            return Ok(None);
        };
        if !section.is_table() {
            return Err(INVALID);
        }
        let config: Self = section.clone().try_into().map_err(redact(INVALID))?;
        if config.limit == Some(0)
            || config.jobs.is_some_and(|n| !(1..=MAX_JOBS).contains(&n))
            || [config.min_score, config.target_score]
                .into_iter()
                .flatten()
                .any(|score| !(0.0..=100.0).contains(&score))
            || config
                .budget
                .as_deref()
                .is_some_and(|s| budget::parse(s).is_err())
            || (config.base.is_some() && !config.changed)
            || [config.base.as_deref(), config.baseline.as_deref()]
                .into_iter()
                .flatten()
                .any(|r| r.trim().is_empty() || r.starts_with('-'))
        {
            return Err(INVALID);
        }
        Ok(config.enabled.unwrap_or(true).then_some(config))
    }

    pub fn check(&self, root: &Path, files: &[String], ci_base: Option<&str>) -> Result<Value> {
        self.run(Some((root, files)), ci_base)
    }

    pub fn plan(&self, ci_base: Option<&str>) -> Result<Value> {
        self.run(None, ci_base)
    }

    fn run(&self, frozen: Option<(&Path, &[String])>, ci_base: Option<&str>) -> Result<Value> {
        let dry = frozen.is_none();
        let checks = Checks {
            regression: self.fail_on_regression,
            new_survivors: self.fail_on_new_survivors,
        };
        if !dry && (self.record || ((checks.enabled() || self.explain) && self.baseline.is_none()))
        {
            history::preflight()?;
        }
        let checkpoint = (self.resume && !dry).then(resume::Checkpoint::default);
        let verify_improvement =
            self.verify_improvement || self.optimize_suggestions || self.target_score.is_some();
        let verify_suggestions = self.verify_suggestions || verify_improvement;
        let options = Options {
            dry,
            frozen,
            budget: self
                .budget
                .as_deref()
                .map(budget::parse)
                .transpose()?
                .unwrap_or_default(),
            suggest: self.suggest || self.explain || verify_suggestions,
            verify_suggestions,
            verify_improvement,
            apply_suggestions: false,
            export_suggestions: false,
            optimize: self.optimize_suggestions,
            target: self.target_score,
            explain: self.explain,
            changed: self.changed,
            base: if self.changed {
                self.base.as_deref().or(ci_base)
            } else {
                None
            },
            baseline: self.baseline.as_deref(),
            file: None,
            limit: self.limit.unwrap_or(DEFAULT_LIMIT),
            jobs: self.jobs.unwrap_or(1),
            cache: self.cache || self.resume,
            resume: checkpoint.as_ref(),
            record: self.record,
            checks,
            minimum: self.min_score,
        };
        if dry {
            // Share candidate selection without starting a deadline or locking a checkpoint.
            let preview = run_pass(Options {
                suggest: false,
                budget: Default::default(),
                ..options
            })?;
            return Ok(json!({
                "id":"mutation","status":if self.changed && preview["selected"] == 0 {"skipped"} else {"planned"},
                "reason":if preview["selected"] == 0 {Some("no_mutations")} else {None},
                "required":!(self.changed && preview["selected"] == 0),"requires":"test",
                "test_selection":"full","changed":self.changed,"revision":preview["revision"],
                "git_baseline":preview["git_baseline"],"minimum":options.minimum,
                "limit":options.limit,"jobs":options.jobs,"budget_ms":options.budget.limit.map(|d| d.as_millis()),
                "cache":options.cache,"resume":self.resume,"record":self.record,
                "fail_on_regression":checks.regression,"fail_on_new_survivors":checks.new_survivors,
                "suggest":options.suggest,"explain":options.explain,"verify_suggestions":verify_suggestions,
                "verify_improvement":verify_improvement,"optimize_suggestions":options.optimize,"target_score":options.target,
                "candidates":preview["candidates"],"selected":preview["selected"],"mutations":preview["mutations"]
            }));
        }
        let mut step = pass(options)?;
        // A diff without eligible lines has no score to enforce.
        if self.changed && step["reason"] == "no_mutations" {
            step["exit"] = json!(0);
            step["status"] = json!("skipped");
        } else if step["status"] == "completed" {
            step["status"] = json!("passed");
        }
        Ok(step)
    }
}

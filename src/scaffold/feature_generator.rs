//! `soli generate feature <context/name>` — a feature slice: one folder of
//! `app/features/` holding a use case, the controller that serves it, and
//! its spec (#1297).
//!
//! ```text
//! soli generate feature billing/pay_invoice
//!   -> app/features/billing/pay_invoice/pay_invoice.sl             (Billing::PayInvoice)
//!      app/features/billing/pay_invoice/pay_invoice_controller.sl  (Billing::PayInvoiceController)
//!      app/features/billing/pay_invoice/pay_invoice_spec.sl
//!      config/routes.sl  + post("/billing/pay_invoice", "billing/pay_invoice#create")
//! ```
//!
//! The leading segments are the bounded context (`Billing`, or
//! `Billing::Refunds` for `billing/refunds/issue_credit`), the last one the
//! use case. A slice's controller is keyed by its class
//! (`Billing::PayInvoiceController` → `billing/pay_invoice`), so the route
//! names that key.

use std::path::{Path, PathBuf};

use crate::scaffold::app_generator::{append_routes_once, write_file};
use crate::scaffold::utils::{to_pascal_case, to_snake_case};

/// A slice's names, from `billing/pay_invoice`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Slice {
    /// `["billing"]`: the folders, and the modules, of the context.
    pub context: Vec<String>,
    /// `pay_invoice`
    pub name: String,
}

impl Slice {
    /// `billing/pay_invoice`, `Billing::PayInvoice` or `billing::pay_invoice`
    /// (any case). `Err` for an empty name or segment.
    pub(crate) fn parse(input: &str) -> Result<Slice, String> {
        let usage = "generate feature takes context/use_case, e.g. billing/pay_invoice";
        let segments: Vec<String> = input
            .replace("::", "/")
            .split('/')
            .map(|segment| to_snake_case(segment.trim()))
            .collect();
        if segments
            .iter()
            .any(|s| s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            return Err(format!("'{input}': {usage}"));
        }
        let Some((name, context)) = segments.split_last() else {
            return Err(usage.to_string());
        };
        if name.starts_with(|c: char| c.is_ascii_digit()) {
            return Err(format!("'{input}': a use case name starts with a letter"));
        }
        Ok(Slice {
            context: context.to_vec(),
            name: name.clone(),
        })
    }

    /// `billing/pay_invoice`: the folder under `app/features/`, and the
    /// controller's route key.
    pub(crate) fn key(&self) -> String {
        let mut parts = self.context.clone();
        parts.push(self.name.clone());
        parts.join("/")
    }

    /// `Billing` (`Billing::Refunds` nested), empty without a context.
    fn module(&self) -> String {
        self.context
            .iter()
            .map(|s| to_pascal_case(s))
            .collect::<Vec<_>>()
            .join("::")
    }

    /// `PayInvoice`
    fn class(&self) -> String {
        to_pascal_case(&self.name)
    }

    /// `Billing::PayInvoice`
    fn qualified(&self) -> String {
        match self.module() {
            module if module.is_empty() => self.class(),
            module => format!("{module}::{}", self.class()),
        }
    }

    /// `Pay invoice`
    fn title(&self) -> String {
        let words = self.name.replace('_', " ");
        let mut chars = words.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => words,
        }
    }

    /// `post("/billing/pay_invoice", "billing/pay_invoice#create")`
    fn route(&self) -> String {
        format!("post(\"/{key}\", \"{key}#create\")", key = self.key())
    }
}

/// `body` inside `module A` / `module B` for each part of `module`,
/// indented to match; `body` itself as it is without one.
fn in_modules(module: &str, body: &str) -> String {
    if module.is_empty() {
        return body.to_string();
    }
    let parts: Vec<&str> = module.split("::").collect();
    let mut out = String::new();
    for (depth, part) in parts.iter().enumerate() {
        out.push_str(&format!("{}module {part}\n", "  ".repeat(depth)));
    }
    let indent = "  ".repeat(parts.len());
    for line in body.lines() {
        if line.is_empty() {
            out.push('\n');
        } else {
            out.push_str(&format!("{indent}{line}\n"));
        }
    }
    for depth in (0..parts.len()).rev() {
        out.push_str(&format!("{}end\n", "  ".repeat(depth)));
    }
    out
}

/// The use case: what the slice does, callable from the controller, a job
/// or a spec.
fn use_case_source(slice: &Slice) -> String {
    let body = format!(
        "# {title}: the use case. The controller, a job or a spec calls it;\n\
         # it holds the rules, and asks a port (`adapter(...)`) for anything\n\
         # outside the app.\n\
         class {class}\n  \
           static def call(input: Hash) -> Hash\n    \
             {{\"done\": true, \"input\": input}}\n  \
           end\n\
         end\n",
        title = slice.title(),
        class = slice.class(),
    );
    in_modules(&slice.module(), &body)
}

/// The controller: HTTP in, the use case, HTTP out.
fn controller_source(slice: &Slice) -> String {
    let body = format!(
        "class {class}Controller < Controller\n  \
           # POST /{key}\n  \
           def create(req)\n    \
             render_json({class}.call(params))\n  \
           end\n\
         end\n",
        class = slice.class(),
        key = slice.key(),
    );
    in_modules(&slice.module(), &body)
}

/// The spec, beside the code it tests: the use case alone, then served.
fn spec_source(slice: &Slice) -> String {
    format!(
        "feature(\"{title}\") do\n  \
           scenario(\"the use case runs on its own\") do\n    \
             result = {qualified}.call({{\"id\": \"1\"}})\n    \
             assert_eq(result[\"done\"], true)\n  \
           end\n\n  \
           scenario(\"POST /{key} answers what the use case returns\") do\n    \
             response = post(\"/{key}\", {{\"id\": \"1\"}})\n    \
             assert_eq(res_status(response), 200)\n    \
             assert_eq(res_json(response)[\"done\"], true)\n  \
           end\n\
         end\n",
        title = slice.title(),
        qualified = slice.qualified(),
        key = slice.key(),
    )
}

/// The files a slice is made of, relative to the app, with their source.
pub(crate) fn slice_files(slice: &Slice) -> Vec<(PathBuf, String)> {
    let dir = PathBuf::from("app/features").join(slice.key());
    vec![
        (
            dir.join(format!("{}.sl", slice.name)),
            use_case_source(slice),
        ),
        (
            dir.join(format!("{}_controller.sl", slice.name)),
            controller_source(slice),
        ),
        (
            dir.join(format!("{}_spec.sl", slice.name)),
            spec_source(slice),
        ),
    ]
}

/// Generate the slice `name` (`billing/pay_invoice`) into the app at `folder`.
pub fn create_feature(folder: &str, name: &str) -> Result<(), String> {
    let app_path = Path::new(folder);
    if !app_path.join("app").is_dir() {
        return Err(format!(
            "'{folder}' does not look like a Soli app (no app/ directory). \
             Run this inside a project created with `soli new`."
        ));
    }
    let slice = Slice::parse(name)?;
    let dir = app_path.join("app/features").join(slice.key());
    if dir.exists() {
        return Err(format!(
            "app/features/{} already exists: a slice is generated once",
            slice.key()
        ));
    }
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create app/features/{}: {e}", slice.key()))?;
    println!("\nGenerating feature {}:", slice.qualified());
    for (path, source) in slice_files(&slice) {
        write_file(&app_path.join(&path), &source)?;
        println!("  \x1b[32mcreate\x1b[0m {}", path.display());
    }
    let route = slice.route();
    append_routes_once(
        app_path,
        &route,
        &format!(
            "\n# {} (app/features/{})\n{route}\n",
            slice.title(),
            slice.key()
        ),
        &slice.key(),
    )?;
    println!(
        "\nRun its spec with: soli test app/features/{}\n",
        slice.key()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(input: &str) -> Result<Vec<(String, String)>, String> {
        Ok(slice_files(&Slice::parse(input)?)
            .into_iter()
            .map(|(path, source)| (path.to_string_lossy().replace('\\', "/"), source))
            .collect())
    }

    #[test]
    fn a_name_gives_the_context_and_the_use_case() -> Result<(), String> {
        let slice = Slice::parse("Billing::PayInvoice")?;
        assert_eq!(slice.key(), "billing/pay_invoice");
        assert_eq!(slice.qualified(), "Billing::PayInvoice");
        assert_eq!(
            slice.route(),
            "post(\"/billing/pay_invoice\", \"billing/pay_invoice#create\")"
        );
        assert_eq!(Slice::parse("refund")?.qualified(), "Refund");
        assert_eq!(
            Slice::parse("billing/refunds/issue_credit")?.qualified(),
            "Billing::Refunds::IssueCredit"
        );
        for bad in [
            "",
            "billing/",
            "/x",
            "billing/pay-invoice",
            "billing/9lives",
        ] {
            assert!(Slice::parse(bad).is_err(), "{bad:?} was accepted");
        }
        Ok(())
    }

    #[test]
    fn the_slice_is_its_use_case_controller_and_spec() -> Result<(), String> {
        let files = sources("billing/pay_invoice")?;
        let paths: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            paths,
            [
                "app/features/billing/pay_invoice/pay_invoice.sl",
                "app/features/billing/pay_invoice/pay_invoice_controller.sl",
                "app/features/billing/pay_invoice/pay_invoice_spec.sl",
            ]
        );
        assert!(files[0].1.starts_with("module Billing\n"), "{}", files[0].1);
        assert!(
            files[0].1.contains("  class PayInvoice\n"),
            "{}",
            files[0].1
        );
        assert!(
            files[1]
                .1
                .contains("  class PayInvoiceController < Controller\n"),
            "{}",
            files[1].1
        );
        assert!(
            files[1].1.contains("# POST /billing/pay_invoice\n"),
            "{}",
            files[1].1
        );
        assert!(
            files[2].1.contains("Billing::PayInvoice.call("),
            "{}",
            files[2].1
        );
        Ok(())
    }

    /// What is written parses, and each file is what the server loads it as
    /// (`feature_files`): the use case with the models, the controller with
    /// the controllers, the spec never.
    #[test]
    fn the_server_loads_each_file_as_its_name_says() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("app"))?;
        std::fs::create_dir_all(dir.path().join("config"))?;
        let root = dir.path().to_string_lossy().to_string();
        create_feature(&root, "billing/refunds/issue_credit")?;
        let feature_dir = dir.path().join("app/features/billing/refunds/issue_credit");
        for entry in std::fs::read_dir(&feature_dir)? {
            let path = entry?.path();
            let source = std::fs::read_to_string(&path)?;
            let tokens = crate::lexer::Scanner::new(&source).scan_tokens()?;
            crate::parser::Parser::new(tokens).parse()?;
        }
        let found = crate::serve::feature_files(&dir.path().join("app"));
        let names = |paths: &[PathBuf]| -> Vec<String> {
            paths
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                .collect()
        };
        assert_eq!(names(&found.code), ["issue_credit.sl"]);
        assert_eq!(names(&found.controllers), ["issue_credit_controller.sl"]);
        let routes = std::fs::read_to_string(dir.path().join("config/routes.sl"))?;
        assert!(
            routes.contains(
                "post(\"/billing/refunds/issue_credit\", \"billing/refunds/issue_credit#create\")"
            ),
            "{routes}"
        );
        assert!(
            create_feature(&root, "billing/refunds/issue_credit").is_err(),
            "a slice generated twice"
        );
        Ok(())
    }
}

//! Controller scaffolding generator

use std::fs;
use std::path::Path;

use crate::scaffold::app_generator::write_file;
use crate::scaffold::templates::controller;
use crate::scaffold::utils::{to_pascal_case, to_snake_case, to_snake_case_plural};
use crate::scaffold::FieldDefinition;

/// Create a controller for a scaffold
pub fn create_controller(
    app_path: &Path,
    name: &str,
    fields: &[FieldDefinition],
) -> Result<(), String> {
    // `invoices#index` is `InvoicesController` in `invoices_controller.sl`,
    // the plural the routes name.
    let resource_name = to_snake_case_plural(name);
    let controller_name = to_pascal_case(&resource_name) + "Controller";
    let model_name = to_pascal_case(name);
    let model_var = to_snake_case(name);

    // Whitelist shape for permit() — mass-assignment protection. SoliDB is
    // schemaless, so anything not filtered here would persist verbatim.
    let permitted_params = fields
        .iter()
        .map(|f| format!(r#"      "{}": true"#, f.to_snake_case()))
        .collect::<Vec<_>>()
        .join(",\n");

    let permitted_params = if permitted_params.is_empty() {
        "      # (no fields defined)".to_string()
    } else {
        permitted_params
    };

    let content = controller::controller_template(
        &controller_name,
        &resource_name,
        &model_name,
        &model_var,
        &permitted_params,
    );

    let controller_path = app_path
        .join("app/controllers")
        .join(format!("{}_controller.sl", resource_name));
    write_file(&controller_path, &content)?;
    Ok(())
}

/// A hash literal with a valid sample value for each field, for the spec.
fn sample_attrs(fields: &[FieldDefinition]) -> String {
    let pairs: Vec<String> = fields
        .iter()
        .map(|f| {
            let name = f.to_snake_case();
            let value = match f.field_type.as_str() {
                "integer" | "int" | "number" => "1".to_string(),
                "float" | "decimal" => "1.5".to_string(),
                "boolean" | "bool" => "true".to_string(),
                "date" => r#""2026-01-15""#.to_string(),
                "datetime" => r#""2026-01-15T10:30""#.to_string(),
                "email" => r#""user@example.com""#.to_string(),
                "url" => r#""https://example.com""#.to_string(),
                _ => format!(r#""Sample {name}""#),
            };
            format!(r#""{name}": {value}"#)
        })
        .collect();
    format!("{{{}}}", pairs.join(", "))
}

/// The example group that submits the form as a browser does: every value is
/// text, and the record must hold each field's own type. JSON, which the other
/// examples post, would carry the types itself and prove nothing.
fn form_tests(
    fields: &[FieldDefinition],
    resource_path: &str,
    model_name: &str,
    model_var: &str,
) -> String {
    let mut body = Vec::new();
    let mut asserts = Vec::new();
    let mut unchecked = Vec::new();
    for f in fields {
        let name = f.to_snake_case();
        let declared = f.declaration().unwrap_or_default();
        let (text, expected) = match f.field_type.as_str() {
            "integer" | "int" => ("12", "12"),
            "float" | "number" => ("1.5", "1.5"),
            "decimal" => ("19.90", "19.90D"),
            "boolean" | "bool" => ("true", "true"),
            "date" => ("2026-01-15", r#""2026-01-15""#),
            "datetime" => (
                "2026-01-15T10:30",
                r#"DateTime.parse("2026-01-15T10:30:00Z")"#,
            ),
            "email" => ("user@example.com", r#""user@example.com""#),
            "url" => ("https://example.com", r#""https://example.com""#),
            _ => ("Sample", r#""Sample""#),
        };
        // The hidden input of `check_box` comes first; the last value wins.
        if declared.contains(": Bool") {
            body.push(format!("{name}=false"));
            unchecked.push(name.clone());
        }
        body.push(format!(
            "{name}={}",
            text.replace('@', "%40").replace(':', "%3A")
        ));
        if !declared.is_empty() {
            asserts.push(format!("      assert_eq(saved.{name}, {expected})"));
        }
    }
    if asserts.is_empty() {
        return String::new();
    }
    // One pair per line: the whole form on one is past the linter's width.
    let body = body
        .iter()
        .map(|pair| format!(r#"        "{pair}""#))
        .collect::<Vec<_>>()
        .join(",\n");
    let asserts = asserts.join("\n");
    let uncheck_test = if unchecked.is_empty() {
        String::new()
    } else {
        let body: Vec<String> = unchecked.iter().map(|n| format!("{n}=false")).collect();
        let asserts: Vec<String> = unchecked
            .iter()
            .map(|n| format!("      assert_eq({model_name}.find(record._key).{n}, false)"))
            .collect();
        let hidden: Vec<String> = unchecked
            .iter()
            .map(|n| {
                format!(
                    r#"      assert_contains(res_body(page), "type=\"hidden\" name=\"{n}\" value=\"false\"")"#
                )
            })
            .collect();
        format!(
            r#"

    test("unchecking a box is saved") do
      record = _create_{model_var}()
      page = get("/{resource_path}/#{{record._key}}/edit")
{hidden}
      put("/{resource_path}/#{{record._key}}", "{body}", _form_headers())
{asserts}
    end"#,
            hidden = hidden.join("\n"),
            body = body.join("&"),
            asserts = asserts.join("\n"),
        )
    };
    format!(
        r#"  # What a browser sends: every value is text. The record holds the types the
  # model declares.
  describe("the form") do
    test("is saved with the model's types") do
      before = {model_name}.all.map {{ |record| record._key }}
      form = [
{body}
      ]
      response = post("/{resource_path}", form.join("&"), _form_headers())
      assert_eq(res_status(response), 302)
      saved = {model_name}.all.find {{ |record| !before.includes?(record._key) }}
{asserts}
    end{uncheck_test}
  end

"#
    )
}

/// Create controller tests for a scaffold
pub fn create_tests(app_path: &Path, name: &str, fields: &[FieldDefinition]) -> Result<(), String> {
    let resource_path = to_snake_case_plural(name);

    let tests_dir = app_path.join("tests");
    let controllers_dir = tests_dir.join("controllers");

    if !controllers_dir.exists() {
        fs::create_dir_all(&controllers_dir).map_err(|e| {
            format!(
                "Failed to create directory '{}': {}",
                controllers_dir.display(),
                e
            )
        })?;
    }

    // The template appends "Controller" itself (`describe("{0}Controller")`), so
    // pass the bare resource name — appending here produced
    // `describe("UsersControllerController")`.
    // The fields the model validates for presence (see `create_model`), blank:
    // what the 422 cases post.
    let validated: Vec<String> = fields
        .iter()
        .filter(|f| {
            matches!(
                f.field_type.as_str(),
                "string" | "text" | "email" | "password" | "url"
            )
        })
        .map(|f| format!(r#""{}": """#, f.to_snake_case()))
        .collect();
    let blank_attrs = (!validated.is_empty()).then(|| format!("{{{}}}", validated.join(", ")));
    let controller_test_content = controller::controller_test_template(
        &to_pascal_case(&resource_path),
        &resource_path,
        &to_pascal_case(name),
        &to_snake_case(name),
        &sample_attrs(fields),
        blank_attrs.as_deref(),
        &form_tests(
            fields,
            &resource_path,
            &to_pascal_case(name),
            &to_snake_case(name),
        ),
    );

    let controller_test_path =
        controllers_dir.join(format!("{}_controller_spec.sl", resource_path));
    write_file(&controller_test_path, &controller_test_content)?;
    println!("  Created: {}", controller_test_path.display());

    Ok(())
}

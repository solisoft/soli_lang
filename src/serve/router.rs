//! Convention-based routing for MVC controllers.
//!
//! Routes are derived from controller path + function name:
//! - `home_controller.sl` maps to root `/`
//! - `users_controller.sl` maps to `/users`
//! - `admin/merchants_controller.sl` maps to `/admin/merchants`
//!   (handler key `admin/merchants`, class `AdminMerchantsController`)
//! - Function names map to HTTP methods and actions:
//!   - `index()` → GET on collection (e.g., `/users`)
//!   - `show(id)` → GET with param (e.g., `/users/:id`)
//!   - `create()` → POST on collection
//!   - `update(id)` → PUT with param
//!   - `destroy(id)` → DELETE with param
//!   - Other functions → GET `/controller/function_name`

use crate::error::RuntimeError;

/// A route derived from a controller.
#[derive(Debug, Clone)]
pub struct ControllerRoute {
    pub method: String,
    pub path: String,
    pub function_name: String,
}

/// Derive routes from a controller file.
///
/// # Arguments
/// * `controller_name` - The controller filename without extension (e.g., "users_controller")
/// * `source` - The source code of the controller
pub fn derive_routes_from_controller(
    controller_name: &str,
    source: &str,
) -> Result<Vec<ControllerRoute>, RuntimeError> {
    let functions = extract_function_names(source);
    derive_routes_from_functions(controller_name, functions)
}

/// AST twin of `derive_routes_from_controller`, for protected bundles whose
/// controller files are serialized ASTs instead of source text.
pub fn derive_routes_from_program(
    controller_name: &str,
    program: &crate::ast::Program,
) -> Result<Vec<ControllerRoute>, RuntimeError> {
    let functions = program
        .statements
        .iter()
        .filter_map(|stmt| match &stmt.kind {
            crate::ast::StmtKind::Function(decl) => Some(decl.name.clone()),
            _ => None,
        })
        .collect();
    derive_routes_from_functions(controller_name, functions)
}

fn derive_routes_from_functions(
    controller_name: &str,
    functions: Vec<String>,
) -> Result<Vec<ControllerRoute>, RuntimeError> {
    let base_path = controller_base_path(controller_name);

    Ok(functions
        .iter()
        .filter_map(|name| derive_route(&base_path, name))
        .collect())
}

/// Get the base path for a controller.
///
/// Accepts either a bare controller filename stem (`home_controller`,
/// `users_controller`) or a nested key with `/` separators
/// (`admin/merchants_controller`).
///
/// - `home_controller` → `/`
/// - `users_controller` → `/users`
/// - `admin/merchants_controller` → `/admin/merchants`
pub fn controller_base_path(controller_name: &str) -> String {
    let name = controller_name.trim_end_matches("_controller");

    if name == "home" {
        "/".to_string()
    } else {
        format!("/{}", name)
    }
}

/// The names of the functions a controller's source declares.
///
/// `fn name(...)` and `def name(...)` are the same keyword to the lexer, and a
/// function without parameters may leave out its `()`.
fn extract_function_names(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            line.strip_prefix("fn ")
                .or_else(|| line.strip_prefix("def "))
        })
        .map(|rest| {
            rest.trim_start()
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '(' | '{'))
                .collect::<String>()
        })
        .filter(|name| !name.is_empty())
        .collect()
}

/// Derive a route from a function name using conventions.
fn derive_route(base_path: &str, func_name: &str) -> Option<ControllerRoute> {
    let is_home = base_path == "/";

    match func_name {
        // RESTful actions
        "index" => Some(ControllerRoute {
            method: "GET".to_string(),
            path: base_path.to_string(),
            function_name: func_name.to_string(),
        }),

        "show" => Some(ControllerRoute {
            method: "GET".to_string(),
            path: if is_home {
                "/:id".to_string()
            } else {
                format!("{}/:id", base_path)
            },
            function_name: func_name.to_string(),
        }),

        "create" => Some(ControllerRoute {
            method: "POST".to_string(),
            path: base_path.to_string(),
            function_name: func_name.to_string(),
        }),

        "update" => Some(ControllerRoute {
            method: "PUT".to_string(),
            path: if is_home {
                "/:id".to_string()
            } else {
                format!("{}/:id", base_path)
            },
            function_name: func_name.to_string(),
        }),

        "destroy" => Some(ControllerRoute {
            method: "DELETE".to_string(),
            path: if is_home {
                "/:id".to_string()
            } else {
                format!("{}/:id", base_path)
            },
            function_name: func_name.to_string(),
        }),

        "edit" => Some(ControllerRoute {
            method: "GET".to_string(),
            path: if is_home {
                "/:id/edit".to_string()
            } else {
                format!("{}/:id/edit", base_path)
            },
            function_name: func_name.to_string(),
        }),

        // `new` and custom actions - map to GET /{base}/{action}
        _ => {
            // Skip private/helper functions (starting with _)
            if func_name.starts_with('_') {
                return None;
            }

            Some(ControllerRoute {
                method: "GET".to_string(),
                path: if is_home {
                    format!("/{}", func_name)
                } else {
                    format!("{}/{}", base_path, func_name)
                },
                function_name: func_name.to_string(),
            })
        }
    }
}

/// The class a controller key names, `get` looking up a global: for
/// `billing/invoices`, `BillingInvoicesController`, then
/// `Billing::InvoicesController` (a controller in its bounded context's
/// module), then `InvoicesController`.
pub fn lookup_controller_class(
    controller_key: &str,
    get: impl Fn(&str) -> Option<crate::interpreter::value::Value>,
) -> Option<crate::interpreter::value::Value> {
    use crate::interpreter::value::Value;
    let is_class = |v: &Value| matches!(v, Value::Class(_));
    // An `Action` is keyed by its own class name (`Billing::PayInvoice`).
    if let Some(class_name) = crate::serve::app_loader::action_class_name(controller_key) {
        let found = match class_name.rsplit_once("::") {
            Some((module, simple)) => {
                crate::interpreter::domain::resolve_in_namespace(module, simple, &get)
            }
            None => get(&class_name).filter(is_class),
        };
        if found.is_some() {
            return found;
        }
    }
    if let Some(class) = get(&to_pascal_case_controller(controller_key)).filter(is_class) {
        return Some(class);
    }
    let (namespace, simple) = controller_key.rsplit_once('/')?;
    let simple_class = to_pascal_case_controller(simple);
    let module = namespace
        .split('/')
        .map(|segment| {
            let mut name = to_pascal_case_controller(segment);
            name.truncate(name.len() - "Controller".len());
            name
        })
        .collect::<Vec<_>>()
        .join("::");
    crate::interpreter::domain::resolve_in_namespace(&module, &simple_class, &get)
        .or_else(|| get(&simple_class).filter(is_class))
}

/// Convert a controller key (e.g., "posts", "user_profiles", "admin/merchants")
/// to PascalCase class name (e.g., "PostsController", "UserProfilesController",
/// "AdminMerchantsController"). Both `_` and `/` act as word separators.
pub fn to_pascal_case_controller(controller_key: &str) -> String {
    let mut result = String::new();
    let mut capitalize_next = true;

    for c in controller_key.chars() {
        if c == '_' || c == '/' {
            capitalize_next = true;
        } else if capitalize_next {
            result.push(c.to_ascii_uppercase());
            capitalize_next = false;
        } else {
            result.push(c);
        }
    }

    result.push_str("Controller");
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_controller_base_path() {
        assert_eq!(controller_base_path("home_controller"), "/");
        assert_eq!(controller_base_path("users_controller"), "/users");
        assert_eq!(controller_base_path("blog_posts_controller"), "/blog_posts");
        assert_eq!(
            controller_base_path("admin/merchants_controller"),
            "/admin/merchants"
        );
    }

    #[test]
    fn test_to_pascal_case_controller() {
        assert_eq!(to_pascal_case_controller("posts"), "PostsController");
        assert_eq!(
            to_pascal_case_controller("user_profiles"),
            "UserProfilesController"
        );
        assert_eq!(
            to_pascal_case_controller("admin/merchants"),
            "AdminMerchantsController"
        );
        assert_eq!(
            to_pascal_case_controller("admin/user_profiles"),
            "AdminUserProfilesController"
        );
    }

    #[test]
    fn test_extract_function_names() {
        let source = r#"
fn index(req: Any) -> Any {
    return {"status": 200};
}

fn show(req: Any) -> Any {
    return {"status": 200};
}

fn _helper() {
    // private
}
"#;

        assert_eq!(extract_function_names(source), ["index", "show", "_helper"]);
    }

    #[test]
    fn test_extract_function_names_no_parens() {
        // Soli allows omitting `()` for zero-arg functions. The route parser
        // must recognise this form, otherwise function-based controllers
        // written in the idiomatic style (e.g. `fn builtins_websocket` in
        // www/app/controllers/docs_controller.sl) silently have no actions
        // registered and every request 500s with "Action not found".
        let source = r#"
fn index
    render("home")
end

fn show
    render("show")
end

fn create(req)
    return {"status": 201};
end
"#;

        assert_eq!(extract_function_names(source), ["index", "show", "create"]);
    }

    #[test]
    fn test_derive_routes_no_parens() {
        // Same scenario as test_extract_function_names_no_parens but via the
        // higher-level entry point, to lock in the end-to-end behaviour.
        let routes = derive_routes_from_controller(
            "docs_controller",
            r#"
fn index
    render("docs/index")
end

fn show
    render("docs/show")
end
"#,
        )
        .unwrap();

        assert!(routes.iter().any(|r| r.function_name == "index"));
        assert!(routes.iter().any(|r| r.function_name == "show"));
    }

    #[test]
    fn test_derive_routes() {
        let routes = derive_routes_from_controller(
            "users_controller",
            r#"
fn index(req: Any) -> Any { return {}; }
fn show(req: Any) -> Any { return {}; }
fn create(req: Any) -> Any { return {}; }
fn update(req: Any) -> Any { return {}; }
fn destroy(req: Any) -> Any { return {}; }
fn custom_action(req: Any) -> Any { return {}; }
fn _private() { }
"#,
        )
        .unwrap();

        // Should have 6 routes (private function excluded)
        assert_eq!(routes.len(), 6);

        // Check specific routes
        let index = routes.iter().find(|r| r.function_name == "index").unwrap();
        assert_eq!(index.method, "GET");
        assert_eq!(index.path, "/users");

        let show = routes.iter().find(|r| r.function_name == "show").unwrap();
        assert_eq!(show.method, "GET");
        assert_eq!(show.path, "/users/:id");

        let create = routes.iter().find(|r| r.function_name == "create").unwrap();
        assert_eq!(create.method, "POST");
        assert_eq!(create.path, "/users");
    }

    /// Every convention: the verb and the path, at a name and at the root.
    const CONVENTIONS: [(&str, &str, &str, &str); 8] = [
        ("index", "GET", "/users", "/"),
        ("show", "GET", "/users/:id", "/:id"),
        ("create", "POST", "/users", "/"),
        ("update", "PUT", "/users/:id", "/:id"),
        ("destroy", "DELETE", "/users/:id", "/:id"),
        ("new", "GET", "/users/new", "/new"),
        ("edit", "GET", "/users/:id/edit", "/:id/edit"),
        ("report", "GET", "/users/report", "/report"),
    ];

    /// The same functions read from the source and from its AST: the routes of
    /// a protected bundle are those of the app it was made from.
    fn both_ways(controller: &str, source: &str) -> Result<Vec<(String, String, String)>, String> {
        let tuple = |r: ControllerRoute| (r.function_name, r.method, r.path);
        let read = derive_routes_from_controller(controller, source).map_err(|e| e.to_string())?;
        let program = crate::parse(source).map_err(|e| e.to_string())?;
        let parsed = derive_routes_from_program(controller, &program).map_err(|e| e.to_string())?;
        let read: Vec<_> = read.into_iter().map(tuple).collect();
        assert_eq!(read, parsed.into_iter().map(tuple).collect::<Vec<_>>());
        Ok(read)
    }

    #[test]
    fn each_convention_has_its_verb_and_its_path() -> Result<(), String> {
        let source: String = CONVENTIONS
            .iter()
            .map(|(name, ..)| format!("def {name}(req) {{ return 1; }}\n"))
            .chain(["def _helper { return 1; }\n".to_string()])
            .collect();
        for (controller, at) in [("users_controller", 0), ("home_controller", 1)] {
            let expected: Vec<_> = CONVENTIONS
                .iter()
                .map(|(name, verb, named, root)| {
                    let path = [named, root][at];
                    (name.to_string(), verb.to_string(), path.to_string())
                })
                .collect();
            assert_eq!(both_ways(controller, &source)?, expected);
        }
        Ok(())
    }

    /// However a declaration is written, it is a route: parameters over
    /// several lines had none, and a parenthesis in the body was in the name.
    #[test]
    fn a_declaration_is_read_however_it_is_written() -> Result<(), String> {
        let source = "def one{ 1 }\nfn  two ( req ) { 2 }\ndef three(\n  req\n)\n  3\nend\n\
                      def four { print(\"x\") }\nfn five() -> Int { 5 }\nlet six = 6\n";
        let names: Vec<_> = both_ways("users_controller", source)?
            .into_iter()
            .map(|(name, ..)| name)
            .collect();
        assert_eq!(names, ["one", "two", "three", "four", "five"]);
        Ok(())
    }

    #[test]
    fn a_controller_class_is_found_where_it_may_be() {
        use crate::interpreter::value::{Class, Value};
        let class = |name: &str| {
            Value::Class(std::rc::Rc::new(Class {
                name: name.to_string(),
                ..Default::default()
            }))
        };
        // What is defined, and the class the key names.
        let found = |key: &str, defined: &[&str]| {
            let found =
                lookup_controller_class(key, |name| defined.contains(&name).then(|| class(name)));
            match found {
                Some(Value::Class(class)) => class.name.clone(),
                _ => String::new(),
            }
        };
        let (whole, simple) = ("BillingInvoicesController", "InvoicesController");
        assert_eq!(found("billing/invoices", &[whole, simple]), whole);
        assert_eq!(found("billing/invoices", &[simple]), simple);
        assert_eq!(found("billing/invoices", &[]), "");
        assert_eq!(found("invoices", &[simple]), simple);
        assert_eq!(found("invoices", &[whole]), "");
        // In its context's module, and in a module of that module.
        let module = |name: &str, inner: Value| {
            let module = Class {
                name: name.to_string(),
                ..Default::default()
            };
            if let Value::Class(inner) = inner {
                let mut nested = module.nested_classes.borrow_mut();
                nested.insert(inner.name.clone(), inner);
            }
            Value::Class(std::rc::Rc::new(module))
        };
        let within = |key: &str, outer: Value| {
            let found = lookup_controller_class(key, |name| match &outer {
                Value::Class(class) if class.name == name => Some(outer.clone()),
                _ => None,
            });
            matches!(found, Some(Value::Class(class)) if class.name == simple)
        };
        assert!(within("billing/invoices", module("Billing", class(simple))));
        let nested = module("Billing", module("Europe", class(simple)));
        assert!(within("billing/europe/invoices", nested));
        assert!(!within("sales/invoices", module("Billing", class(simple))));
        // What is not a class is no controller.
        let other = |_: &str| Some(Value::Int(1));
        assert!(lookup_controller_class("billing/invoices", other).is_none());
        assert!(lookup_controller_class("invoices", other).is_none());
    }
}

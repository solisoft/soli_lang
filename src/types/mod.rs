//! Type system module re-exported from `soli-types`, plus [`runtime_globals`]
//! which introspects `solilang`'s registered builtins and preludes.

pub use soli_types::{checker, environment, generics, hooks, type_repr, xml_classes};
pub use soli_types::{RuntimeGlobal, Type, TypeChecker};

pub mod runtime_globals;

#[cfg(test)]
mod runtime_tests;

#[cfg(all(test, feature = "eui"))]
mod eui_window_tests {
    fn check(source: &str) -> Result<(), String> {
        crate::install_runtime_hooks();
        crate::type_check_source_with_ambient(source, None, &[])
            .map(|_| ())
            .map_err(|errs| {
                errs.iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            })
    }

    #[test]
    fn a_window_script_can_call_the_catalogue_anywhere() {
        let source = r#"
def make_button()
  button("y", "go")
end

def handler(event_data)
  {}
end

def view(state)
  label = button("x", "go")
  column({}, [label, make_button()])
end

eui_window("t", "handler", "view", {"title": "t"})
"#;
        let result = check(source);
        assert!(result.is_ok(), "{:?}", result);
    }

    #[test]
    fn a_script_without_a_window_does_not_get_the_catalogue() {
        let source = "def view()\n  label = button(\"x\", \"go\")\n  label\nend\n";
        assert!(check(source).is_err());
    }
}

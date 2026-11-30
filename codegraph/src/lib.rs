//! Multi-language code-structure extraction for `soli graph`.
//!
//! Given a file's language and source, produce language-agnostic
//! [`Def`]/[`EdgeRef`] records (classes, methods, functions, imports, …). The
//! `soli` crate maps these onto its graph `Node`/`Edge` schema, so all of the
//! storage / embedding / query machinery is reused unchanged.
//!
//! Parsing is tree-sitter based. Each language contributes a grammar plus a
//! small set of tree-sitter queries; call resolution is deliberately left to
//! the caller (best-effort name matching), so this crate only reports *what is
//! defined* and *what is referenced by name*.

mod lang;

pub use lang::Language;

/// A definition extracted from a source file.
#[derive(Debug, Clone, PartialEq)]
pub struct Def {
    /// `class`, `module`, `method`, `function`, `interface`, `enum`, `constant`.
    pub kind: String,
    /// Short name (`authenticate`).
    pub name: String,
    /// Qualified name where the grammar makes it cheap (`User#authenticate`,
    /// `User.authenticate`); otherwise equal to `name`.
    pub qualified_name: String,
    /// 1-based start line.
    pub line: u32,
    /// Readable signature line, when available.
    pub signature: String,
    /// Superclass / extended type, for `inherits` edges.
    pub superclass: Option<String>,
    /// Byte range of the definition in the source (for the embedded snippet).
    pub start_byte: usize,
    pub end_byte: usize,
}

/// A by-name reference extracted from a source file. The caller resolves the
/// target against the project's definitions.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeRef {
    /// `imports`, `inherits`, `implements`, `calls`, `instantiates`.
    pub kind: String,
    /// The referenced name/path as written in source.
    pub target: String,
    /// Qualified name of the enclosing definition (empty at file scope), so the
    /// caller can attribute a `calls` edge to the right method/function.
    pub from_qualified: String,
    pub line: u32,
}

/// The result of extracting one file.
#[derive(Debug, Clone, Default)]
pub struct Extraction {
    pub defs: Vec<Def>,
    pub edges: Vec<EdgeRef>,
}

/// Map a file extension to a supported [`Language`], or `None` for extensions
/// we only chunk-embed (templates, config, unknown).
pub fn language_for_extension(ext: &str) -> Option<Language> {
    lang::language_for_extension(ext)
}

/// Extract definitions and by-name edges from one source file.
pub fn extract(language: Language, source: &str) -> Extraction {
    lang::extract(language, source)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defs_extract(ext: &str, src: &str) -> Extraction {
        extract(language_for_extension(ext).expect("known ext"), src)
    }

    fn has_def(out: &Extraction, kind: &str, qn: &str) -> bool {
        out.defs
            .iter()
            .any(|d| d.kind == kind && d.qualified_name == qn)
    }

    fn has_edge(out: &Extraction, kind: &str, target: &str) -> bool {
        out.edges
            .iter()
            .any(|e| e.kind == kind && e.target == target)
    }

    fn has_edge_from(out: &Extraction, kind: &str, target: &str, from: &str) -> bool {
        out.edges
            .iter()
            .any(|e| e.kind == kind && e.target == target && e.from_qualified == from)
    }

    #[test]
    fn python_calls_name_their_receiver() {
        let src = r#"
class ActionService(BaseService):
    def insert_action(self, action: Action, repo: "ActionRepository"):
        self.validate(action)
        super().insert(action)
        repo.add(action)
        helper = Helper()
        helper.run()
        service = ServiceRegistry.get(AuditService)
        service.log(action)
        service = make_service()
        service.flush()
        notify(action)
        ActionRepository.count()
        unknown.thing()
"#;
        let out = defs_extract("py", src);
        let from = "ActionService.insert_action";
        for target in [
            "self.validate",
            "super.insert",
            "ActionRepository.add",
            "Helper.run",
            "AuditService.log",
            "notify",
            "ActionRepository.count",
        ] {
            assert!(has_edge_from(&out, "calls", target, from), "{target}");
        }
        assert!(has_edge_from(&out, "instantiates", "Helper", from));
        // `service` was reassigned to an unknown value: no receiver.
        assert!(!has_edge(&out, "calls", "AuditService.flush"));
        assert!(!out.edges.iter().any(|e| e.target.ends_with(".flush")));
        assert!(!out.edges.iter().any(|e| e.target.ends_with(".thing")));
    }

    #[test]
    fn python_flask_routes_tables_and_sqlalchemy() {
        let src = r#"
bp = Blueprint("bp_actions", __name__, url_prefix="/actions")

class Action(Base):
    __tablename__ = "todo_item"

@bp.route("/<int:id>")
class ActionResource(MethodView):
    @bp.arguments(Schema)
    def get(self, id):
        return db.session.get(Action, id)
    def post(self, id):
        action = Action(name="x")
        db.session.add(action)
        db.session.execute(update(Action).where(Action.id == id))
    def helper(self):
        pass

@bp.route("/search", methods=["POST", "put"])
def search():
    rows = db.session.execute(select(Action.id, Owner).join(Team)).all()
    Action.query.filter_by(id=1).first()
    found = Action.query.filter_by(id=2).first()
    db.session.delete(found)
    row = db.session.get(Owner, 3)
    db.session.merge(row)

class Team(Base):
    def save(self):
        db.session.add(self)
"#;
        let out = defs_extract("py", src);
        assert!(has_edge(&out, "blueprint", "bp\t/actions"));
        assert!(has_edge_from(&out, "table", "todo_item", "Action"));
        assert!(has_edge_from(
            &out,
            "route",
            "bp\tGET\t/<int:id>",
            "ActionResource.get"
        ));
        assert!(has_edge_from(
            &out,
            "route",
            "bp\tPOST\t/<int:id>",
            "ActionResource.post"
        ));
        assert!(!out
            .edges
            .iter()
            .any(|e| e.kind == "route" && e.from_qualified.ends_with("helper")));
        assert!(has_edge_from(&out, "route", "bp\tPOST\t/search", "search"));
        assert!(has_edge_from(&out, "route", "bp\tPUT\t/search", "search"));
        assert!(has_edge_from(
            &out,
            "db_read",
            "Action\tget",
            "ActionResource.get"
        ));
        assert!(has_edge_from(
            &out,
            "db_write",
            "Action\tadd",
            "ActionResource.post"
        ));
        assert!(has_edge_from(
            &out,
            "db_write",
            "Action\tupdate",
            "ActionResource.post"
        ));
        assert!(has_edge_from(&out, "db_write", "Action\tdelete", "search"));
        assert!(has_edge_from(&out, "db_write", "Owner\tmerge", "search"));
        assert!(has_edge_from(&out, "db_write", "self\tadd", "Team.save"));
        for target in [
            "Action\tselect",
            "Owner\tselect",
            "Team\tjoin",
            "Action\tquery",
        ] {
            assert!(has_edge_from(&out, "db_read", target, "search"), "{target}");
        }
    }

    #[test]
    fn ruby_class_method_and_inherits() {
        let out = defs_extract(
            "rb",
            "class User < ApplicationRecord\n  def authenticate(pw)\n  end\nend\n",
        );
        assert!(has_def(&out, "class", "User"));
        assert!(has_def(&out, "method", "User#authenticate"));
        assert!(has_edge(&out, "inherits", "ApplicationRecord"));
    }

    #[test]
    fn python_class_method_and_inherits() {
        let out = defs_extract(
            "py",
            "import os\nclass User(Base):\n    def authenticate(self, pw):\n        pass\n",
        );
        assert!(has_def(&out, "class", "User"));
        assert!(has_def(&out, "method", "User.authenticate"));
        assert!(has_edge(&out, "inherits", "Base"));
        assert!(has_edge(&out, "imports", "os"));
    }

    #[test]
    fn javascript_class_method_function_import() {
        let out = defs_extract(
            "js",
            "import { x } from './util';\nclass User extends Base {\n  authenticate(pw) {}\n}\nfunction helper() {}\n",
        );
        assert!(has_def(&out, "class", "User"));
        assert!(has_def(&out, "method", "User#authenticate"));
        assert!(has_def(&out, "function", "helper"));
        assert!(has_edge(&out, "inherits", "Base"));
        assert!(has_edge(&out, "imports", "./util"));
    }

    #[test]
    fn typescript_interface_and_class() {
        let out = defs_extract(
            "ts",
            "interface Named { name: string }\nclass User implements Named {\n  greet(): void {}\n}\n",
        );
        assert!(has_def(&out, "interface", "Named"));
        assert!(has_def(&out, "class", "User"));
        assert!(has_def(&out, "method", "User#greet"));
    }

    #[test]
    fn rust_struct_impl_trait() {
        let out = defs_extract(
            "rs",
            "use std::io;\nstruct User;\ntrait Auth { fn ok(&self); }\nimpl Auth for User {\n  fn ok(&self) {}\n}\n",
        );
        assert!(has_def(&out, "class", "User"));
        assert!(has_def(&out, "interface", "Auth"));
        assert!(has_def(&out, "method", "User::ok"));
        assert!(has_edge(&out, "implements", "Auth"));
        assert!(has_edge(&out, "imports", "std::io"));
    }

    #[test]
    fn csharp_class_method_inherits() {
        let out = defs_extract(
            "cs",
            "using System;\nclass User : Base, IAuth {\n  public void Login() {}\n}\n",
        );
        assert!(has_def(&out, "class", "User"));
        assert!(has_def(&out, "method", "User.Login"));
        assert!(has_edge(&out, "inherits", "Base"));
        assert!(has_edge(&out, "implements", "IAuth"));
        assert!(has_edge(&out, "imports", "System"));
    }

    #[test]
    fn csharp_emits_calls_and_instantiates() {
        let out = defs_extract(
            "cs",
            "class Account {\n  public void Save() {\n    var log = new Logger();\n    log.Write(\"x\");\n    Validate();\n    var items = new List<int>();\n  }\n}\n",
        );
        // `new Logger()` and a namespace/generic form both reduce to a simple name.
        assert!(has_edge_from(
            &out,
            "instantiates",
            "Logger",
            "Account.Save"
        ));
        assert!(has_edge(&out, "instantiates", "List")); // generic stripped
                                                         // `log.Write(...)` → callee `Write`; bare `Validate()` → `Validate`.
        assert!(has_edge_from(&out, "calls", "Write", "Account.Save"));
        assert!(has_edge_from(&out, "calls", "Validate", "Account.Save"));
    }
}

//! `Policy`: the deny-by-default authorization base.
//!
//! `soli generate auth` used to copy every predicate into `ApplicationPolicy`.
//! The predicates now live here, so a new app's `ApplicationPolicy < Policy`
//! only keeps the constructor. An app that already copied the old class is
//! unchanged: nothing it defines is named `Policy`.

use crate::interpreter::Interpreter;

/// Loaded before application code, the way `Mailer` is.
pub const POLICY_PRELUDE: &str = r#"
class Policy
  user: Any

  def index?
    false
  end

  def show?
    false
  end

  def create?
    false
  end

  def new?
    @create?
  end

  def update?
    false
  end

  def edit?
    @update?
  end

  def destroy?
    false
  end

  def signed_in?
    !@user.nil?
  end
end
"#;

static POLICY_PROGRAM: std::sync::OnceLock<Result<crate::ast::Program, String>> =
    std::sync::OnceLock::new();

pub(crate) fn policy_program() -> Result<&'static crate::ast::Program, String> {
    POLICY_PROGRAM
        .get_or_init(|| {
            let tokens = crate::lexer::Scanner::new(POLICY_PRELUDE)
                .scan_tokens()
                .map_err(|error| format!("policy prelude lex error: {error}"))?;
            crate::parser::Parser::new(tokens)
                .parse()
                .map_err(|error| format!("policy prelude parse error: {error}"))
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// Define `Policy` when this interpreter does not have it yet.
pub fn ensure_prelude(interpreter: &mut Interpreter) {
    if interpreter.global_env().borrow().get("Policy").is_some() {
        return;
    }
    let program = match policy_program() {
        Ok(program) => program,
        Err(error) => {
            eprintln!("{error}");
            return;
        }
    };
    if let Err(error) = crate::serve::app_loader::load_on_vm(
        interpreter,
        program,
        std::path::Path::new("<policy prelude>"),
    ) {
        eprintln!("policy prelude execute error: {error}");
    }
}

//! The functions that Soli compiles itself, and those that it would compile if
//! their types were written: the native compiler says which, and why not.

use std::collections::{HashMap, HashSet};

use super::findings::in_words;
use super::scan::Scan;
use super::{Def, Signature};
use crate::ast::{Parameter, Program, Stmt, StmtKind, TypeAnnotation, TypeKind};

/// What the native compiler makes of a program: its functions are named by
/// their line and their name.
pub struct Kernels {
    pub taken: HashSet<(u32, String)>,
    /// Those that have all their types, and why they are not compiled.
    pub refused: HashMap<(u32, String), String>,
}

impl Kernels {
    pub fn of(program: &Program) -> Self {
        let names = crate::native::Names {
            is_bound: &|_| false,
            is_assigned: &|_| false,
        };
        let found = crate::native::eligibility::analyze(program, &names);
        let taken = found.funcs.iter().zip(&found.decls);
        let taken = taken.map(|(kernel, decl)| (kernel.line, decl.name().to_string()));
        let refused = found.refusals.iter().map(|refusal| {
            let name = refusal.name.rsplit(['.', '#']).next();
            let name = name.unwrap_or(&refusal.name).to_string();
            ((refusal.line, name), refusal.reason.clone())
        });
        Kernels {
            taken: taken.collect(),
            refused: refused.collect(),
        }
    }
}

/// A signature whose missing types are those that the uses tell.
pub struct Typed {
    /// `None` for one that is written already.
    params: Vec<Option<TypeKind>>,
    returns: Option<TypeKind>,
    /// The parameters whose numbers could have decimals, and the result.
    guesses: Vec<String>,
    guesses_result: bool,
}

/// An annotation that the parser added is `Any`.
fn is_written(param: &Parameter) -> bool {
    !matches!(&param.type_annotation.kind, TypeKind::Named(name) if name == "Any")
}

fn shown(kind: &TypeKind) -> String {
    TypeAnnotation::new(kind.clone(), crate::span::Span::default()).to_string()
}

impl Typed {
    pub fn of(scan: &Scan, def: Def) -> Option<Typed> {
        let mut typed = Typed {
            params: Vec::new(),
            returns: None,
            guesses: Vec::new(),
            guesses_result: false,
        };
        for (param, var) in def.params.iter().zip(&scan.vars) {
            let kind = match is_written(param) {
                true => None,
                false => Some(var.ty.for_kernel()?),
            };
            if kind.is_some() && var.ty.is_any_number() {
                typed.guesses.push(format!("`{}`", param.name));
            }
            typed.params.push(kind);
        }
        if def.returns.is_none() {
            // The engine checks a result: `nil` would raise.
            if scan.gives_nil {
                return None;
            }
            typed.returns = Some(scan.gives.for_kernel()?);
            typed.guesses_result = scan.gives.is_any_number();
        }
        Some(typed)
    }

    fn write(&self, params: &mut [Parameter], returns: &mut Option<TypeAnnotation>) {
        for (param, kind) in params.iter_mut().zip(&self.params) {
            if let Some(kind) = kind {
                param.type_annotation.kind = kind.clone();
            }
        }
        if let Some(kind) = &self.returns {
            let span = crate::span::Span::default();
            *returns = Some(TypeAnnotation::new(kind.clone(), span));
        }
    }

    pub fn signature(&self, def: Def) -> Signature {
        let mut to_write = Vec::new();
        let mut params = Vec::new();
        for (param, kind) in def.params.iter().zip(&self.params) {
            let kind = kind.as_ref();
            let missing = kind.map(|kind| format!("{}: {}", param.name, shown(kind)));
            to_write.extend(missing.clone());
            params.push(
                missing.unwrap_or_else(|| format!("{}: {}", param.name, param.type_annotation)),
            );
        }
        let returns = match (&self.returns, def.returns) {
            (Some(kind), _) => {
                let missing = format!("-> {}", shown(kind));
                to_write.push(missing.clone());
                missing
            }
            (None, Some(said)) => format!("-> {said}"),
            (None, None) => String::new(),
        };
        let start = if def.is_static { "static def" } else { "def" };
        let text = format!("{start} {}({}) {returns}", def.name, params.join(", "));
        Signature {
            text: text.trim_end().to_string(),
            to_write,
        }
    }

    /// What to check before these types are written. A wrong one on a parameter
    /// only leaves the function as it was; a wrong one on the result raises.
    pub fn note(&self) -> Option<String> {
        let mut guesses = self.guesses.clone();
        if self.guesses_result {
            guesses.push("the result".into());
        }
        let checked = match self.guesses_result {
            true => " Soli checks the result: one with decimals would raise.",
            false => "",
        };
        (!guesses.is_empty()).then(|| {
            let guesses = in_words(&guesses);
            format!(
                "`Int` is a guess for {guesses}: write `Float` if there can be decimals.{checked}"
            )
        })
    }
}

/// `program` with these signatures, as the native compiler would read it.
pub fn with_types(program: &Program, typed: &HashMap<(u32, &str), Typed>) -> Program {
    fn write(stmt: &mut Stmt, typed: &HashMap<(u32, &str), Typed>) {
        match &mut stmt.kind {
            StmtKind::Export(inner) => write(inner, typed),
            StmtKind::Function(decl) => {
                if let Some(types) = typed.get(&(decl.span.line, decl.name.as_str())) {
                    types.write(&mut decl.params, &mut decl.return_type);
                }
            }
            StmtKind::Class(class) => {
                for method in &mut class.methods {
                    if let Some(types) = typed.get(&(method.span.line, method.name.as_str())) {
                        types.write(&mut method.params, &mut method.return_type);
                    }
                }
            }
            _ => {}
        }
    }
    let mut program = program.clone();
    for stmt in &mut program.statements {
        write(stmt, typed);
    }
    program
}

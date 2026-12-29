//! Bytecode disassembler for debug output.

use super::chunk::{Chunk, Constant, FunctionProto};
use super::opcode::Op;

/// Disassemble a function prototype to a human-readable string.
pub fn disassemble(proto: &FunctionProto) -> String {
    let mut out = String::new();
    let name = if proto.name.is_empty() {
        "<script>"
    } else {
        &proto.name
    };
    out.push_str(&format!(
        "== {} (arity={}, upvalues={}) ==\n",
        name,
        proto.arity,
        proto.upvalue_descriptors.len()
    ));
    disassemble_chunk(&proto.chunk, &mut out);

    // Recursively disassemble nested functions
    for constant in &proto.chunk.constants {
        if let Constant::Function(nested) = constant {
            out.push('\n');
            out.push_str(&disassemble(nested));
        }
    }
    out
}

fn disassemble_chunk(chunk: &Chunk, out: &mut String) {
    for (offset, op) in chunk.code.iter().enumerate() {
        let line = chunk.lines.get(offset).copied().unwrap_or(0);
        let line_str = if offset > 0 && chunk.lines.get(offset - 1).copied() == Some(line) {
            "   |".to_string()
        } else {
            format!("{:4}", line)
        };
        out.push_str(&format!("{:04} {} ", offset, line_str));
        disassemble_op(op, chunk, out);
        out.push('\n');
    }
}

fn disassemble_op(op: &Op, chunk: &Chunk, out: &mut String) {
    match op {
        Op::ConstantWide(idx) => {
            let val = chunk.wide_constants.get(*idx as usize);
            out.push_str(&format!(
                "CONSTANT_WIDE {:>5}  ; {}",
                idx,
                format_constant(val)
            ));
        }
        Op::Constant(idx) => {
            let val = chunk.constants.get(*idx as usize);
            out.push_str(&format!("CONSTANT {:>5} ({})", idx, format_constant(val)));
        }
        Op::Symbol(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("SYMBOL       {:>5} (:{})", idx, name));
        }
        Op::Null => out.push_str("NULL"),
        Op::PushNulls(count) => out.push_str(&format!("PUSH_NULLS       {count:>3}")),
        Op::True => out.push_str("TRUE"),
        Op::False => out.push_str("FALSE"),
        Op::Pop => out.push_str("POP"),
        Op::Dup => out.push_str("DUP"),
        Op::Nip => out.push_str("NIP"),
        Op::GetLocal(slot) => out.push_str(&format!("GET_LOCAL    {:>5}", slot)),
        Op::SetLocal(slot) => out.push_str(&format!("SET_LOCAL    {:>5}", slot)),
        Op::GetGlobal(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("GET_GLOBAL   {:>5} ({})", idx, name));
        }
        Op::SetGlobal(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("SET_GLOBAL   {:>5} ({})", idx, name));
        }
        Op::DefineGlobal(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("DEF_GLOBAL   {:>5} ({})", idx, name));
        }
        Op::GetUpvalue(idx) => out.push_str(&format!("GET_UPVALUE  {:>5}", idx)),
        Op::SetUpvalue(idx) => out.push_str(&format!("SET_UPVALUE  {:>5}", idx)),
        Op::CloseUpvalue => out.push_str("CLOSE_UPVALUE"),
        Op::Add => out.push_str("ADD"),
        Op::Subtract => out.push_str("SUBTRACT"),
        Op::Multiply => out.push_str("MULTIPLY"),
        Op::Divide => out.push_str("DIVIDE"),
        Op::Modulo => out.push_str("MODULO"),
        Op::Negate => out.push_str("NEGATE"),
        Op::Equal => out.push_str("EQUAL"),
        Op::NotEqual => out.push_str("NOT_EQUAL"),
        Op::CaseEq => out.push_str("CASE_EQ"),
        Op::CaseInRange(exclusive) => out.push_str(if *exclusive {
            "CASE_IN_RANGE exclusive"
        } else {
            "CASE_IN_RANGE"
        }),
        Op::Less => out.push_str("LESS"),
        Op::LessEqual => out.push_str("LESS_EQUAL"),
        Op::Greater => out.push_str("GREATER"),
        Op::GreaterEqual => out.push_str("GREATER_EQUAL"),
        Op::Not => out.push_str("NOT"),
        Op::Jump(offset) => out.push_str(&format!("JUMP         {:>5}", offset)),
        Op::JumpIfFalse(offset) => out.push_str(&format!("JUMP_IF_FALSE {:>4}", offset)),
        Op::JumpIfTrue(offset) => out.push_str(&format!("JUMP_IF_TRUE {:>5}", offset)),
        Op::Loop(offset) => out.push_str(&format!("LOOP         {:>5}", offset)),
        Op::JumpIfFalseNoPop(offset) => {
            out.push_str(&format!("JUMP_FALSE_NP {:>4}", offset));
        }
        Op::JumpIfTrueNoPop(offset) => {
            out.push_str(&format!("JUMP_TRUE_NP  {:>4}", offset));
        }
        Op::NullishJump(offset) => out.push_str(&format!("NULLISH_JUMP {:>5}", offset)),
        Op::JumpIfParamSupplied(param_index, offset) => out.push_str(&format!(
            "JUMP_IF_PARAM_SUPPLIED p{} {:>5}",
            param_index, offset
        )),
        Op::Call(argc) => out.push_str(&format!("CALL         {:>5}", argc)),
        Op::CallNamed(argc, names_idx) => out.push_str(&format!(
            "CALL_NAMED   {:>5}  {}",
            argc,
            format_constant(chunk.constants.get(*names_idx as usize))
        )),
        Op::NewNamed(argc, names_idx) => out.push_str(&format!(
            "NEW_NAMED    {:>5}  {}",
            argc,
            format_constant(chunk.constants.get(*names_idx as usize))
        )),
        Op::Closure(idx) => {
            let val = chunk.constants.get(*idx as usize);
            out.push_str(&format!(
                "CLOSURE      {:>5} ({})",
                idx,
                format_constant(val)
            ));
        }
        Op::Return => out.push_str("RETURN"),
        Op::LeaveExpression(locals, way) => {
            out.push_str(&format!("LEAVE_EXPRESSION {locals} {way}"));
        }
        Op::BlockBreak => out.push_str("BLOCK_BREAK"),
        Op::ThisOutsideClass => out.push_str("THIS_OUTSIDE_CLASS"),
        Op::Array(n) => out.push_str(&format!("ARRAY        {:>5}", n)),
        Op::PopDefer => out.push_str("POP_DEFER"),
        Op::ArrayPush => out.push_str("ARRAY_PUSH"),
        Op::AssignConst(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("ASSIGN_CONST      {:>5} ({})", idx, name));
        }
        Op::ShovelConst(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("SHOVEL_CONST      {:>5} ({})", idx, name));
        }
        Op::ShovelMember(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("SHOVEL_MEMBER     {:>5} ({})", idx, name));
        }
        Op::MatchLiteral => out.push_str("MATCH_LITERAL"),
        Op::PushMethod => out.push_str("PUSH_METHOD"),
        Op::Hash(n) => out.push_str(&format!("HASH         {:>5}", n)),
        Op::HashWithKeys(idx, n) => out.push_str(&format!("HASH_W_KEYS  k={:>3} n={:>3}", idx, n)),
        Op::LiteralArray(idx) => out.push_str(&format!(
            "LITERAL_ARRAY {:>4} ({})",
            idx,
            format_constant(chunk.constants.get(*idx as usize))
        )),
        Op::LiteralListIncludes(idx, user_method) => {
            let list = format_constant(chunk.constants.get(*idx as usize));
            out.push_str(&format!("LIST_INCLUDES {:>4} ({})", idx, list));
            if *user_method != super::opcode::NO_USER_METHOD {
                let name = constant_string(chunk, *user_method);
                out.push_str(&format!(" user_method={}", name));
            }
        }
        Op::Range(false) => out.push_str("RANGE"),
        Op::Range(true) => out.push_str("RANGE_EXCL"),
        Op::GetIndex => out.push_str("GET_INDEX"),
        Op::SetIndex => out.push_str("SET_INDEX"),
        Op::BuildString(n) => out.push_str(&format!("BUILD_STRING {:>5}", n)),
        Op::Spread => out.push_str("SPREAD"),
        Op::GetProperty(idx, _, _) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("GET_PROPERTY {:>5} ({})", idx, name));
        }
        Op::GetPropertyOrNull(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("GET_PROPERTY_OR_NULL {:>5} ({})", idx, name));
        }
        Op::GetMethod(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("GET_METHOD {:>5} ({})", idx, name));
        }
        Op::SetProperty(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("SET_PROPERTY {:>5} ({})", idx, name));
        }
        Op::InitProperty(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("INIT_PROPERTY {:>5} ({})", idx, name));
        }
        Op::Class(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("CLASS        {:>5} ({})", idx, name));
        }
        Op::Module(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("MODULE       {:>5} ({})", idx, name));
        }
        Op::Inherit => out.push_str("INHERIT"),
        Op::Include => out.push_str("INCLUDE"),
        Op::Extend => out.push_str("EXTEND"),
        Op::Abstract => out.push_str("ABSTRACT"),
        Op::Interface => out.push_str("INTERFACE"),
        Op::InterfaceParent(child, parent) => {
            out.push_str(&format!(
                "IFACE_PARENT {:>5} ({}) < {} ({})",
                child,
                constant_string(chunk, *child),
                parent,
                constant_string(chunk, *parent)
            ));
        }
        Op::Implements(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("IMPLEMENTS   {:>5} ({})", idx, name));
        }
        Op::Method(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("METHOD       {:>5} ({})", idx, name));
        }
        Op::StaticMethod(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("STATIC_METH  {:>5} ({})", idx, name));
        }
        Op::New(argc) => out.push_str(&format!("NEW          {:>5}", argc)),
        Op::Field(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("FIELD        {:>5} ({})", idx, name));
        }
        Op::StaticField(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("STATIC_FIELD {:>5} ({})", idx, name));
        }
        Op::ConstField(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("CONST_FIELD  {:>5} ({})", idx, name));
        }
        Op::StaticConstField(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("ST_CONST_FLD {:>5} ({})", idx, name));
        }
        Op::DupSecond => out.push_str("DUP_SECOND"),
        Op::ClassTranslate(argc) => out.push_str(&format!("CLASS_TRANSLATE {:>3}", argc)),
        Op::RunStaticBlock => out.push_str("RUN_STATIC_BLOCK"),
        Op::BeginModelBody => out.push_str("BEGIN_MODEL_BODY"),
        Op::EndModelBody => out.push_str("END_MODEL_BODY"),
        Op::WidenIntToFloat => out.push_str("WIDEN_INT_TO_FLOAT"),
        Op::EnterClassBody => out.push_str("ENTER_CLASS_BODY"),
        Op::LeaveClassBody => out.push_str("LEAVE_CLASS_BODY"),
        Op::ClassBodyClass => out.push_str("CLASS_BODY_CLASS"),
        Op::AddMixinHook(included) => out.push_str(&format!("ADD_MIXIN_HOOK {included}")),
        Op::StateMachine => out.push_str("STATE_MACHINE"),
        Op::TryBegin(catch, finally) => {
            out.push_str(&format!("TRY_BEGIN    c:{} f:{}", catch, finally));
        }
        Op::TryEnd => out.push_str("TRY_END"),
        Op::ForceFuture => out.push_str("FORCE_FUTURE"),
        Op::Throw => out.push_str("THROW"),
        Op::Raise(idx) => out.push_str(&format!("RAISE {idx}")),
        Op::CatchMatch(idx, offset) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!(
                "CATCH_MATCH  {:>5} ({}) jump:{}",
                idx, name, offset
            ));
        }
        Op::Rethrow => out.push_str("RETHROW"),
        Op::PopHandler => out.push_str("POP_HANDLER"),
        Op::GetIter => out.push_str("GET_ITER"),
        Op::GetIterRange(false) => out.push_str("GET_ITER_RNG"),
        Op::GetIterRange(true) => out.push_str("GET_ITER_RNG_EXCL"),
        Op::ForIter(offset) => out.push_str(&format!("FOR_ITER     {:>5}", offset)),
        Op::ForIterRange(offset) => out.push_str(&format!("FOR_ITER_RNG {:>5}", offset)),
        Op::Print(n) => out.push_str(&format!("PRINT        {:>5}", n)),
        Op::Import(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("IMPORT       {:>5} ({})", idx, name));
        }
        Op::JsonParse => out.push_str("JSON_PARSE"),
        Op::JsonStringify => out.push_str("JSON_STRINGIFY"),
        Op::TemplateIter => out.push_str("TEMPLATE_ITER"),
        Op::TemplateIsHash => out.push_str("TEMPLATE_IS_HASH"),
        Op::TemplateCaptureStart => out.push_str("TEMPLATE_CAPTURE_START"),
        Op::TemplateCaptureEnd => out.push_str("TEMPLATE_CAPTURE_END"),
        Op::TemplateComponent => out.push_str("TEMPLATE_COMPONENT"),
        Op::TemplatePartial => out.push_str("TEMPLATE_PARTIAL"),
        Op::TemplateContentFor => out.push_str("TEMPLATE_CONTENT_FOR"),
        Op::TemplateYield => out.push_str("TEMPLATE_YIELD"),
        Op::TemplateSlotsStart => out.push_str("TEMPLATE_SLOTS_START"),
        Op::TemplateSlotsEnd => out.push_str("TEMPLATE_SLOTS_END"),
        Op::TemplateUnwind(captures, slots) => {
            out.push_str(&format!("TEMPLATE_UNWIND {:>5} {:>5}", captures, slots))
        }
        Op::TemplateYieldNamed => out.push_str("TEMPLATE_YIELD_NAMED"),
        Op::TemplateWriteConst(idx) => {
            let text = constant_string(chunk, *idx);
            out.push_str(&format!("TEMPLATE_WRITE_CONST {:>5} ({:?})", idx, text));
        }
        Op::TemplateAttrCall => out.push_str("TEMPLATE_ATTR_CALL"),
        Op::TemplateWrite(escaped) => out.push_str(if *escaped {
            "TEMPLATE_WRITE"
        } else {
            "TEMPLATE_WRITE_RAW"
        }),
        Op::IncrLocal(slot) => out.push_str(&format!("INCR_LOCAL   {:>5}", slot)),
        Op::DecrLocal(slot) => out.push_str(&format!("DECR_LOCAL   {:>5}", slot)),
        Op::LessEqualLocalLocal(a, b) => out.push_str(&format!("LE_LL        {:>3},{:>3}", a, b)),
        Op::AddLocalConst(slot, cidx) => {
            out.push_str(&format!("ADD_LC       {:>3},{:>3}", slot, cidx))
        }
        Op::SetLocalPop(slot) => out.push_str(&format!("SET_LOCAL_POP {:>4}", slot)),
        Op::AddLocalsInPlace(a, b) => out.push_str(&format!("ADD_LOCALS_IP {:>4} {:>4}", a, b)),
        Op::AppendLocalConst(slot, cidx) => {
            out.push_str(&format!("APPEND_LC    {:>3},{:>3}", slot, cidx))
        }
        Op::AddLocalConstInPlace(slot, cidx) => {
            out.push_str(&format!("ADD_LC_IP    {:>3},{:>3}", slot, cidx))
        }
        Op::SubLocalConstInPlace(slot, cidx) => {
            out.push_str(&format!("SUB_LC_IP    {:>3},{:>3}", slot, cidx))
        }
        Op::MulLocalConstInPlace(slot, cidx) => {
            out.push_str(&format!("MUL_LC_IP    {:>3},{:>3}", slot, cidx))
        }
        Op::AppendLocal(slot) => out.push_str(&format!("APPEND_LOCAL {:>4}", slot)),
        Op::AppendGlobal(idx) => out.push_str(&format!("APPEND_GLOBAL {:>3}", idx)),
        Op::AppendUpvalue(idx) => out.push_str(&format!("APPEND_UPVAL {:>4}", idx)),
        Op::AddAssignLocal(slot) => out.push_str(&format!("ADD_ASSIGN_L {:>4}", slot)),
        Op::AddAssignUpvalue(idx) => out.push_str(&format!("ADD_ASSIGN_U {:>4}", idx)),
        Op::AddAssignGlobal(idx) => out.push_str(&format!("ADD_ASSIGN_G {:>4}", idx)),
        Op::AppendGlobalConst(name, cidx) => {
            out.push_str(&format!("APPEND_GC    {:>3},{:>3}", name, cidx))
        }
        Op::TestLessEqualJump(offset) => out.push_str(&format!("TEST_LE_JUMP {:>5}", offset)),
        Op::TestLessJump(offset) => out.push_str(&format!("TEST_LT_JUMP {:>5}", offset)),
        Op::SelfOrGlobal(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("SELF_OR_GLOBAL {:>3} ({})", idx, name));
        }
        Op::MarkProtected(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("MARK_PROTECTED {:>3} ({})", idx, name));
        }
        Op::MarkPrivate(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("MARK_PRIVATE {:>5} ({})", idx, name));
        }
        Op::SelfOrGlobalCallee(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("SELF_OR_GLOBAL_CALLEE {:>3} ({})", idx, name));
        }
        Op::CallSelfOrGlobal(idx, argc) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!(
                "CALL_SELF_OR_GLOBAL {:>3} ({}) argc={}",
                idx, name, argc
            ));
        }
        Op::Nop => out.push_str("NOP"),
        Op::AutoInvoke => out.push_str("AUTO_INVOKE"),
        Op::CoverLine(line) => out.push_str(&format!("COVER_LINE {line}")),
        Op::DebugStmt(line) => out.push_str(&format!("DEBUG_STMT {line}")),
        Op::DebugBreak => out.push_str("DEBUG_BREAK"),
        Op::PopIter => out.push_str("POP_ITER"),
        Op::PopRangeComprehension(slot) => {
            out.push_str(&format!("POP_RANGE_COMPREHENSION {:>3}", slot))
        }
        Op::EnumPayload(sl, v, i) => {
            out.push_str(&format!("ENUM_PAYLOAD {:>4} {:>4} {:>3}", sl, v, i))
        }
        Op::EnumHasPayload(sl, v, i) => {
            out.push_str(&format!("ENUM_HAS_PAYLOAD {:>4} {:>4} {:>3}", sl, v, i))
        }
        Op::MatchType(n, off) => out.push_str(&format!("MATCH_TYPE {:>5} {:>5}", n, off)),
        Op::MatchArrayLen(sl, n, at_least) => out.push_str(&format!(
            "MATCH_ARRAY_LEN {:>4} {}{}",
            sl,
            if *at_least != 0 { ">=" } else { "==" },
            n
        )),
        Op::ArrayRestLocal(sl, start) => {
            out.push_str(&format!("ARRAY_REST_LOCAL {:>4} {:>4}", sl, start))
        }
        Op::CallMethodNamed(idx, argc, names_idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!(
                "CALL_METHOD_NAMED {:>3} ({}) argc={} {}",
                idx,
                name,
                argc,
                format_constant(chunk.constants.get(*names_idx as usize))
            ));
        }
        Op::CallSelfOrGlobalNamed(idx, argc, names_idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!(
                "CALL_SELF_OR_GLOBAL_NAMED {:>3} ({}) argc={} {}",
                idx,
                name,
                argc,
                format_constant(chunk.constants.get(*names_idx as usize))
            ));
        }
        Op::CallMethod(idx, argc, block) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("CALL_METHOD  {:>5} ({}) argc={}", idx, name, argc));
            if *block {
                out.push_str(" block");
            }
        }
        Op::CallSuperInit(argc) => {
            out.push_str(&format!("CALL_SUPER_INIT    argc={}", argc));
        }
        Op::GetSuper(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("GET_SUPER         {:>5} ({})", idx, name));
        }
        Op::CallSuperMethod(idx, argc) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!(
                "CALL_SUPER_METHOD {:>5} ({}) argc={}",
                idx, name, argc
            ));
        }
        Op::CallMethodById(idx, argc, mid, block) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!(
                "CALL_MID     {:>5} ({}) argc={} mid={}",
                idx, name, argc, mid
            ));
            if *block {
                out.push_str(" block");
            }
        }
        Op::HashGetConst(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("HASH_GET_C   {:>5} ({})", idx, name));
        }
        Op::HashHasKeyConst(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("HASH_HAS_C   {:>5} ({})", idx, name));
        }
        Op::HashSetConst(idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("HASH_SET_C   {:>5} ({})", idx, name));
        }
        Op::HashGetLocalConst(slot, idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("HGET_L_C     slot={} key={}", slot, name));
        }
        Op::HashGetLocalConst2(slot, k1, k2) => {
            out.push_str(&format!(
                "HGET_L_C2    slot={} {} {}",
                slot,
                constant_string(chunk, *k1),
                constant_string(chunk, *k2)
            ));
        }
        Op::HashGetGlobalConst2(gidx, k1, k2) => {
            out.push_str(&format!(
                "HGET_G_C2    {} {} {}",
                constant_string(chunk, *gidx),
                constant_string(chunk, *k1),
                constant_string(chunk, *k2)
            ));
        }
        Op::HashGetConst2(k1, k2) => {
            out.push_str(&format!(
                "HASH_GET_C2  {} {}",
                constant_string(chunk, *k1),
                constant_string(chunk, *k2)
            ));
        }
        Op::HashHasKeyLocalConst(slot, idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("HHAS_L_C     slot={} key={}", slot, name));
        }
        Op::HashSetLocalConst(slot, idx) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!("HSET_L_C     slot={} key={}", slot, name));
        }
        Op::HashGetGlobalConst(gidx, kidx) => {
            let g = constant_string(chunk, *gidx);
            let k = constant_string(chunk, *kidx);
            out.push_str(&format!("HGET_G_C     {:>5} ({}) key={}", gidx, g, k));
        }
        Op::HashHasKeyGlobalConst(gidx, kidx) => {
            let g = constant_string(chunk, *gidx);
            let k = constant_string(chunk, *kidx);
            out.push_str(&format!("HHAS_G_C     {:>5} ({}) key={}", gidx, g, k));
        }
        Op::HashSetGlobalConst(gidx, kidx) => {
            let g = constant_string(chunk, *gidx);
            let k = constant_string(chunk, *kidx);
            out.push_str(&format!("HSET_G_C     {:>5} ({}) key={}", gidx, g, k));
        }
        Op::SubLocalLocal(a, b) => out.push_str(&format!("SUB_LL       {:>3},{:>3}", a, b)),
        Op::MulLocalLocal(a, b) => out.push_str(&format!("MUL_LL       {:>3},{:>3}", a, b)),
        Op::DivLocalLocal(a, b) => out.push_str(&format!("DIV_LL       {:>3},{:>3}", a, b)),
        Op::ModLocalLocal(a, b) => out.push_str(&format!("MOD_LL       {:>3},{:>3}", a, b)),
        Op::SubLocalConst(slot, cidx) => {
            out.push_str(&format!("SUB_LC       {:>3},{:>3}", slot, cidx))
        }
        Op::MulLocalConst(slot, cidx) => {
            out.push_str(&format!("MUL_LC       {:>3},{:>3}", slot, cidx))
        }
        Op::DivLocalConst(slot, cidx) => {
            out.push_str(&format!("DIV_LC       {:>3},{:>3}", slot, cidx))
        }
        Op::ModLocalConst(slot, cidx) => {
            out.push_str(&format!("MOD_LC       {:>3},{:>3}", slot, cidx))
        }
        Op::LessLocalLocal(a, b) => out.push_str(&format!("LESS_LL      {:>3},{:>3}", a, b)),
        Op::GreaterLocalLocal(a, b) => out.push_str(&format!("GREATER_LL   {:>3},{:>3}", a, b)),
        Op::LessLocalConst(a, c) => out.push_str(&format!("LESS_LC      {:>3},{:>3}", a, c)),
        Op::LessEqualLocalConst(a, c) => out.push_str(&format!("LESS_EQ_LC   {:>3},{:>3}", a, c)),
        Op::GreaterLocalConst(a, c) => out.push_str(&format!("GREATER_LC   {:>3},{:>3}", a, c)),
        Op::GreaterEqualLocalConst(a, c) => {
            out.push_str(&format!("GREATER_EQ_LC {:>3},{:>3}", a, c))
        }
        Op::NotEqualLocalConst(slot, cidx) => {
            out.push_str(&format!("NE_LC        {:>3},{:>3}", slot, cidx))
        }
        Op::EqualLocalConst(slot, cidx) => {
            out.push_str(&format!("EQ_LC        {:>3},{:>3}", slot, cidx))
        }
        Op::TestGreaterJump(offset) => out.push_str(&format!("TEST_GT_JUMP {:>5}", offset)),
        Op::TestGreaterEqualJump(offset) => out.push_str(&format!("TEST_GE_JUMP {:>5}", offset)),
        Op::TestNotEqualJump(offset) => out.push_str(&format!("TEST_NE_JUMP {:>5}", offset)),
        Op::TestEqualJump(offset) => out.push_str(&format!("TEST_EQ_JUMP {:>5}", offset)),
        Op::JumpIfNull(offset) => out.push_str(&format!("JUMP_IF_NULL {:>5}", offset)),
        Op::JumpIfNotNull(offset) => out.push_str(&format!("JUMP_IF_NOT_NULL {:>4}", offset)),
        Op::JumpIfLocalFalsy(slot, offset) => {
            out.push_str(&format!("JUMP_LOCAL_FALSY {:>3} {:>5}", slot, offset))
        }
        Op::JumpIfLocalTruthy(slot, offset) => {
            out.push_str(&format!("JUMP_LOCAL_TRUTHY {:>3} {:>5}", slot, offset))
        }
        Op::EqualLocalLocal(a, b) => out.push_str(&format!("EQ_LL            {:>3},{:>3}", a, b)),
        Op::NotEqualLocalLocal(a, b) => {
            out.push_str(&format!("NE_LL            {:>3},{:>3}", a, b))
        }
        Op::GetLocalProperty(slot, idx, _, _) => {
            let name = constant_string(chunk, *idx);
            out.push_str(&format!(
                "GET_LOCAL_PROP   {:>3},{:>3} ({})",
                slot, idx, name
            ))
        }
        Op::GetLocalIndex(slot, idx_slot) => {
            out.push_str(&format!("GET_LOCAL_INDEX  {:>3},{:>3}", slot, idx_slot))
        }
        Op::GetNestedIndex(obj, arr, idx) => out.push_str(&format!(
            "GET_NESTED_INDEX {:>3},{:>3},{:>3}",
            obj, arr, idx
        )),
        Op::AddNestedIndex(acc, obj, arr, idx) => out.push_str(&format!(
            "ADD_NESTED_INDEX {:>3},{:>3},{:>3},{:>3}",
            acc, obj, arr, idx
        )),
        Op::SetNestedIndex(obj, arr, idx, val) => out.push_str(&format!(
            "SET_NESTED_INDEX {:>3},{:>3},{:>3},{:>3}",
            obj, arr, idx, val
        )),
    }
}

fn constant_string(chunk: &Chunk, idx: u16) -> String {
    match chunk.constants.get(idx as usize) {
        Some(Constant::String(s)) => s.clone().to_string(),
        _ => format!("?{}", idx),
    }
}

fn format_constant(val: Option<&Constant>) -> String {
    match val {
        Some(Constant::Int(n)) => format!("{}", n),
        Some(Constant::Float(n)) => format!("{}", n),
        Some(Constant::Decimal(d)) => format!("{}D", d),
        Some(Constant::String(s)) => format!("\"{}\"", s),
        Some(Constant::Bool(b)) => format!("{}", b),
        Some(Constant::Null) => "null".to_string(),
        Some(Constant::Function(f)) => format!("<fn {}>", f.name),
        Some(Constant::HashKeys(ks)) => format!("HashKeys[{}]", ks.len()),
        Some(Constant::SharedKeys(ks)) => format!("SharedKeys[{}]", ks.as_slice().len()),
        Some(Constant::ArgNames(names)) => {
            let rendered: Vec<&str> = names
                .iter()
                .map(|n| n.as_ref().map(|s| s.as_ref()).unwrap_or("_"))
                .collect();
            format!("ArgNames[{}]", rendered.join(", "))
        }
        Some(Constant::LiteralList(list)) => {
            use super::literal_list::ListLiteral;
            let rendered: Vec<String> = list
                .items
                .iter()
                .map(|item| match item {
                    ListLiteral::Int(n) => n.to_string(),
                    ListLiteral::Float(f) => f.to_string(),
                    ListLiteral::String(s) => format!("\"{}\"", s),
                    ListLiteral::Symbol(s) => format!(":{}", s),
                    ListLiteral::Bool(b) => b.to_string(),
                    ListLiteral::Null => "null".to_string(),
                })
                .collect();
            format!("[{}]", rendered.join(", "))
        }
        None => "???".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn proto(name: &str) -> FunctionProto {
        FunctionProto::new(name.to_string())
    }

    /// Build a single-instruction chunk and return only the body (no header).
    /// Each instruction is on line 1.
    fn body_for(ops: Vec<(Op, usize)>) -> String {
        let mut p = proto("test");
        for (op, line) in ops {
            p.chunk.emit(op, line);
        }
        let full = disassemble(&p);
        // Strip the header line ("== test (...) ==\n").
        full.lines().skip(1).collect::<Vec<_>>().join("\n")
    }

    // ---------- header ----------

    #[test]
    fn header_uses_script_label_when_name_empty() {
        let p = proto("");
        let out = disassemble(&p);
        assert!(out.starts_with("== <script> "), "got: {out}");
        assert!(out.contains("arity=0"));
        assert!(out.contains("upvalues=0"));
    }

    #[test]
    fn header_includes_real_name_arity_and_upvalue_count() {
        let mut p = proto("greet");
        p.arity = 2;
        p.upvalue_descriptors
            .push(super::super::upvalue::UpvalueDescriptor {
                is_local: true,
                index: 0,
            });
        let out = disassemble(&p);
        assert!(out.starts_with("== greet "));
        assert!(out.contains("arity=2"));
        assert!(out.contains("upvalues=1"));
    }

    // ---------- offset & line gutter ----------

    #[test]
    fn lines_are_zero_padded_offsets() {
        let body = body_for(vec![(Op::Null, 1), (Op::Pop, 1)]);
        // Each line begins with a 4-digit offset.
        assert!(body.starts_with("0000 "), "got: {body}");
        let second = body.lines().nth(1).unwrap();
        assert!(second.starts_with("0001 "), "got: {second}");
    }

    #[test]
    fn repeated_line_numbers_use_pipe_marker() {
        // First instruction shows the line number, subsequent ones on
        // the same source line show "   |" instead.
        let body = body_for(vec![(Op::Null, 5), (Op::Pop, 5), (Op::True, 6)]);
        let lines: Vec<&str> = body.lines().collect();
        // First on line 5 → shows "   5".
        assert!(lines[0].contains("   5"), "got: {}", lines[0]);
        // Second on line 5 → shows the "   |" marker.
        assert!(lines[1].contains("   |"), "got: {}", lines[1]);
        // Third on line 6 → shows "   6".
        assert!(lines[2].contains("   6"), "got: {}", lines[2]);
    }

    // ---------- simple ops ----------

    #[test]
    fn nullary_ops_render_their_name_in_caps() {
        for (op, expected) in [
            (Op::Null, "NULL"),
            (Op::True, "TRUE"),
            (Op::False, "FALSE"),
            (Op::Pop, "POP"),
            (Op::Dup, "DUP"),
            (Op::Add, "ADD"),
            (Op::Subtract, "SUBTRACT"),
            (Op::Multiply, "MULTIPLY"),
            (Op::Divide, "DIVIDE"),
            (Op::Negate, "NEGATE"),
            (Op::Equal, "EQUAL"),
            (Op::NotEqual, "NOT_EQUAL"),
            (Op::CaseEq, "CASE_EQ"),
            (Op::CaseInRange(false), "CASE_IN_RANGE"),
            (Op::Not, "NOT"),
            (Op::Return, "RETURN"),
            (Op::CloseUpvalue, "CLOSE_UPVALUE"),
        ] {
            let body = body_for(vec![(op, 1)]);
            assert!(body.contains(expected), "for {op:?}: got body {body:?}");
        }
    }

    // ---------- ops referencing constants ----------

    #[test]
    fn constant_op_renders_int_literal() {
        let mut p = proto("test");
        let idx = p.chunk.add_constant(Constant::Int(42));
        p.chunk.emit(Op::Constant(idx), 1);
        let out = disassemble(&p);
        assert!(out.contains("CONSTANT"));
        assert!(out.contains("(42)"));
    }

    #[test]
    fn constant_op_renders_string_quoted() {
        let mut p = proto("test");
        let idx = p.chunk.add_constant(Constant::String("hi".into()));
        p.chunk.emit(Op::Constant(idx), 1);
        let out = disassemble(&p);
        assert!(out.contains(r#"("hi")"#), "got: {out}");
    }

    #[test]
    fn constant_op_renders_bool_null_decimal() {
        let mut p = proto("test");
        let i_b = p.chunk.add_constant(Constant::Bool(true));
        let i_n = p.chunk.add_constant(Constant::Null);
        let decimal = crate::interpreter::value::DecimalValue::from_literal("19.99").unwrap();
        let i_d = p.chunk.add_constant(Constant::Decimal(decimal));
        p.chunk.emit(Op::Constant(i_b), 1);
        p.chunk.emit(Op::Constant(i_n), 1);
        p.chunk.emit(Op::Constant(i_d), 1);
        let out = disassemble(&p);
        assert!(out.contains("(true)"));
        assert!(out.contains("(null)"));
        // Decimal renders with a trailing 'D' suffix.
        assert!(out.contains("(19.99D)"), "got: {out}");
    }

    #[test]
    fn symbol_op_uses_colon_prefix_when_constant_is_string() {
        let mut p = proto("test");
        let idx = p.chunk.add_constant(Constant::String("name".into()));
        p.chunk.emit(Op::Symbol(idx), 1);
        let out = disassemble(&p);
        assert!(out.contains("SYMBOL"));
        assert!(out.contains("(:name)"), "got: {out}");
    }

    #[test]
    fn get_global_renders_name_from_constant_pool() {
        let mut p = proto("test");
        let idx = p.chunk.add_constant(Constant::String("my_var".into()));
        p.chunk.emit(Op::GetGlobal(idx), 1);
        let out = disassemble(&p);
        assert!(out.contains("GET_GLOBAL"));
        assert!(out.contains("(my_var)"));
    }

    #[test]
    fn get_global_with_non_string_constant_falls_back_to_question_mark_idx() {
        // constant_string returns "?<idx>" when the slot isn't a String.
        let mut p = proto("test");
        let idx = p.chunk.add_constant(Constant::Int(7));
        p.chunk.emit(Op::GetGlobal(idx), 1);
        let out = disassemble(&p);
        assert!(out.contains(&format!("(?{})", idx)), "got: {out}");
    }

    #[test]
    fn slot_ops_render_index() {
        let body = body_for(vec![
            (Op::GetLocal(3), 1),
            (Op::SetLocal(7), 1),
            (Op::GetUpvalue(2), 1),
            (Op::SetUpvalue(4), 1),
        ]);
        assert!(body.contains("GET_LOCAL"));
        assert!(body.contains("SET_LOCAL"));
        assert!(body.contains("GET_UPVALUE"));
        assert!(body.contains("SET_UPVALUE"));
        // The slot indices appear in the output (right-aligned in a
        // 5-wide column, but we check substring-ish).
        assert!(body.contains("3"));
        assert!(body.contains("7"));
    }

    #[test]
    fn push_nulls_renders_its_count() {
        let body = body_for(vec![(Op::PushNulls(6), 1)]);
        assert!(body.contains("PUSH_NULLS"), "got: {body}");
        assert!(body.trim_end().ends_with('6'), "got: {body}");
    }

    #[test]
    fn jump_ops_render_offset() {
        let body = body_for(vec![
            (Op::Jump(10), 1),
            (Op::JumpIfFalse(20), 1),
            (Op::JumpIfTrue(21), 1),
            (Op::Loop(5), 1),
            (Op::JumpIfFalseNoPop(2), 1),
            (Op::JumpIfTrueNoPop(3), 1),
            (Op::NullishJump(4), 1),
        ]);
        assert!(body.contains("JUMP "));
        assert!(body.contains("JUMP_IF_FALSE"));
        assert!(body.contains("JUMP_IF_TRUE"));
        assert!(body.contains("LOOP"));
        assert!(body.contains("JUMP_FALSE_NP"));
        assert!(body.contains("JUMP_TRUE_NP"));
        assert!(body.contains("NULLISH_JUMP"));
    }

    // ---------- super-instructions ----------

    #[test]
    fn super_ops_render_in_short_form() {
        let body = body_for(vec![
            (Op::EqualLocalLocal(1, 2), 1),
            (Op::NotEqualLocalLocal(1, 2), 1),
            (Op::JumpIfLocalFalsy(0, 2), 1),
            (Op::JumpIfLocalTruthy(0, 2), 1),
        ]);
        assert!(body.contains("EQ_LL"));
        assert!(body.contains("NE_LL"));
        assert!(body.contains("JUMP_LOCAL_FALSY"));
        assert!(body.contains("JUMP_LOCAL_TRUTHY"));
    }

    #[test]
    fn get_local_property_includes_property_name() {
        let mut p = proto("test");
        let idx = p.chunk.add_constant(Constant::String("foo".into()));
        p.chunk.emit(Op::GetLocalProperty(2, idx, 0, 0), 1);
        let out = disassemble(&p);
        assert!(out.contains("GET_LOCAL_PROP"));
        assert!(out.contains("(foo)"));
    }

    // ---------- nested function recursion ----------

    #[test]
    fn nested_function_appears_after_outer_with_blank_line() {
        let mut outer = proto("outer");
        outer.chunk.emit(Op::Null, 1);
        let mut inner = FunctionProto::new("inner".to_string());
        inner.chunk.emit(Op::Return, 1);
        outer
            .chunk
            .add_constant(Constant::Function(Arc::new(inner)));

        let out = disassemble(&outer);
        // Both function headers must appear.
        assert!(out.contains("== outer "));
        assert!(out.contains("== inner "));
        // The inner header appears AFTER the outer header.
        let outer_pos = out.find("== outer ").unwrap();
        let inner_pos = out.find("== inner ").unwrap();
        assert!(outer_pos < inner_pos, "outer should come first");
    }

    #[test]
    fn function_constant_in_pool_renders_as_fn_name() {
        // A Function constant that is NOT emitted as code still needs to
        // appear in `format_constant` output if referenced via `Op::Constant`.
        let mut p = proto("outer");
        let inner = FunctionProto::new("nested".to_string());
        let idx = p.chunk.add_constant(Constant::Function(Arc::new(inner)));
        p.chunk.emit(Op::Constant(idx), 1);
        let out = disassemble(&p);
        assert!(out.contains("(<fn nested>)"), "got: {out}");
    }

    // ---------- HashKeys constant ----------

    #[test]
    fn hash_keys_constant_renders_with_count() {
        use crate::interpreter::value::HashKey;
        let mut p = proto("test");
        let keys = Arc::new(vec![
            HashKey::String("a".into()),
            HashKey::String("b".into()),
        ]);
        let idx = p.chunk.add_constant(Constant::HashKeys(keys));
        p.chunk.emit(Op::Constant(idx), 1);
        let out = disassemble(&p);
        assert!(out.contains("(HashKeys[2])"), "got: {out}");
    }

    // ---------- literal lists ----------

    #[test]
    fn literal_list_ops_render_their_elements() {
        use crate::vm::literal_list::{ListLiteral, LiteralList};
        let mut p = proto("test");
        let list = Arc::new(LiteralList {
            items: vec![
                ListLiteral::String("up".into()),
                ListLiteral::Symbol("late".into()),
                ListLiteral::Int(3),
                ListLiteral::Null,
            ],
        });
        let idx = p.chunk.add_constant(Constant::LiteralList(list));
        let name = p.chunk.add_constant(Constant::String("includes?".into()));
        p.chunk.emit(Op::LiteralArray(idx), 1);
        p.chunk.emit(Op::LiteralListIncludes(idx, name), 1);
        p.chunk.emit(
            Op::LiteralListIncludes(idx, crate::vm::opcode::NO_USER_METHOD),
            1,
        );
        let out = disassemble(&p);
        assert!(
            out.contains("LITERAL_ARRAY    0 ([\"up\", :late, 3, null])"),
            "got: {out}"
        );
        assert!(
            out.contains("LIST_INCLUDES    0 ([\"up\", :late, 3, null]) user_method=includes?"),
            "got: {out}"
        );
        assert!(
            out.lines()
                .any(|line| line.ends_with("LIST_INCLUDES    0 ([\"up\", :late, 3, null])")),
            "got: {out}"
        );
    }
}

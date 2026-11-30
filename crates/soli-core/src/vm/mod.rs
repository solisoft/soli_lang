//! Core bytecode IR shared by the VM and `Value` (`VmClosure`, `FunctionProto`).

pub mod chunk;
pub mod literal_list;
pub mod opcode;
pub mod upvalue;

//! VM Opcode Execution
//!
//! Bytecode dispatch and category handlers (memory, arithmetic, comparison,
//! control flow, types, system, fibers/channels).

use super::{
    allocate_null_collection, render_output_value, validate_runtime_cast, value_matches_type_id,
    CallFrame, MAX_COLLECTION_ELEMENTS, VM,
};
use crate::collections::HashMap;
use crate::heap::{Gc, GcCell};
use crate::runtime::math;
use crate::value::{
    ClosureData, InterfaceData, InterfaceIntrinsic, InterfaceMethod, TupleData, Value,
};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use lira_core::opcode::Opcode;

impl VM {
    /// Execute a single opcode, returning Some(exit_code) for Halt, None otherwise
    pub(super) fn execute_opcode(&mut self, opcode: Opcode) -> Result<Option<i32>, String> {
        match opcode {
            Opcode::Nop => Ok(None),

            // ── Typed integer arithmetic: no Value tag matching ──
            Opcode::IAdd => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Int(a.wrapping_add(b)));
                Ok(None)
            }
            Opcode::ISub => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Int(a.wrapping_sub(b)));
                Ok(None)
            }
            Opcode::IMul => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Int(a.wrapping_mul(b)));
                Ok(None)
            }
            Opcode::IDiv => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                if b == 0 {
                    return Err("Division by zero".to_string());
                }
                self.stack.push(Value::Int(a.wrapping_div(b)));
                Ok(None)
            }
            Opcode::IMod => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                if b == 0 {
                    return Err("Modulo by zero".to_string());
                }
                self.stack.push(Value::Int(a.wrapping_rem(b)));
                Ok(None)
            }
            Opcode::INeg => {
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Int(a.wrapping_neg()));
                Ok(None)
            }

            // ── Typed float arithmetic ──
            Opcode::FAdd => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Float(a + b));
                Ok(None)
            }
            Opcode::FSub => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Float(a - b));
                Ok(None)
            }
            Opcode::FMul => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Float(a * b));
                Ok(None)
            }
            Opcode::FDiv => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Float(a / b));
                Ok(None)
            }
            Opcode::FMod => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Float(a % b));
                Ok(None)
            }
            Opcode::FNeg => {
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Float(-a));
                Ok(None)
            }

            // ── Typed integer comparison ──
            Opcode::IEq => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Bool(a == b));
                Ok(None)
            }
            Opcode::INe => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Bool(a != b));
                Ok(None)
            }
            Opcode::ILt => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Bool(a < b));
                Ok(None)
            }
            Opcode::ILe => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Bool(a <= b));
                Ok(None)
            }
            Opcode::IGt => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Bool(a > b));
                Ok(None)
            }
            Opcode::IGe => {
                let b = self.pop_int_fast()?;
                let a = self.pop_int_fast()?;
                self.stack.push(Value::Bool(a >= b));
                Ok(None)
            }

            // ── Typed float comparison ──
            Opcode::FEq => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Bool(a == b));
                Ok(None)
            }
            Opcode::FNe => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Bool(a != b));
                Ok(None)
            }
            Opcode::FLt => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Bool(a < b));
                Ok(None)
            }
            Opcode::FLe => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Bool(a <= b));
                Ok(None)
            }
            Opcode::FGt => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Bool(a > b));
                Ok(None)
            }
            Opcode::FGe => {
                let b = self.pop_float_fast()?;
                let a = self.pop_float_fast()?;
                self.stack.push(Value::Bool(a >= b));
                Ok(None)
            }

            // Stack / local / object / array / closure data operations
            Opcode::LoadConst
            | Opcode::Pop
            | Opcode::Dup
            | Opcode::CopyValue
            | Opcode::LoadLocal
            | Opcode::StoreLocal
            | Opcode::GetField
            | Opcode::SetField
            | Opcode::NewObject
            | Opcode::NewStruct
            | Opcode::InterfaceBox
            | Opcode::NewArray
            | Opcode::ArrayGet
            | Opcode::ArraySet
            | Opcode::ArrayLen
            | Opcode::ArrayPush
            | Opcode::ArrayPop
            | Opcode::NewTuple
            | Opcode::TupleSet
            | Opcode::MakeClosure
            | Opcode::LoadCapture => self.execute_memory(opcode),

            // Arithmetic operations
            Opcode::Add
            | Opcode::Sub
            | Opcode::Mul
            | Opcode::Div
            | Opcode::Mod
            | Opcode::Neg
            | Opcode::Pow => self.execute_arithmetic(opcode),

            // Comparison / logical / bitwise operations
            Opcode::Eq
            | Opcode::Ne
            | Opcode::Lt
            | Opcode::Le
            | Opcode::Gt
            | Opcode::Ge
            | Opcode::And
            | Opcode::Or
            | Opcode::Not
            | Opcode::BitAnd
            | Opcode::BitOr
            | Opcode::BitXor
            | Opcode::BitNot
            | Opcode::Shl
            | Opcode::Shr
            | Opcode::UShr => self.execute_comparison(opcode),

            // Control flow and function call/return
            Opcode::Jump
            | Opcode::JumpIfTrue
            | Opcode::JumpIfFalse
            | Opcode::Call
            | Opcode::TailCall
            | Opcode::CallHost
            | Opcode::InterfaceCall
            | Opcode::Return
            | Opcode::Halt => self.execute_control_flow(opcode),

            // Type operations
            Opcode::TypeIs | Opcode::Cast | Opcode::InterfaceIs => self.execute_type(opcode),

            // System operations
            Opcode::Print
            | Opcode::Println
            | Opcode::Assert
            | Opcode::Collect
            | Opcode::Syscall => self.execute_system(opcode),

            // Fiber and channel operations
            Opcode::Spawn
            | Opcode::Yield
            | Opcode::FiberId
            | Opcode::ChanNew
            | Opcode::ChanSend
            | Opcode::ChanRecv
            | Opcode::ChanClose
            | Opcode::Select => self.execute_fiber_channel(opcode),
        }
    }

    /// Stack, local variable, object, array and closure-data operations.
    #[inline(always)]
    fn execute_memory(&mut self, opcode: Opcode) -> Result<Option<i32>, String> {
        match opcode {
            // Stack operations
            Opcode::LoadConst => {
                let index = self.read_u16()? as usize;
                let constant = self
                    .program
                    .constants
                    .get(index)
                    .cloned()
                    .ok_or_else(|| format!("Invalid constant index: {}", index))?;
                self.stack.push(constant);
            }

            Opcode::Pop => {
                // Use safe pop to respect stack base
                self.pop()?;
            }

            Opcode::Dup => {
                if self.stack.len() <= self.stack_base() {
                    return Err("Stack underflow".to_string());
                }
                let value = self.stack.last().cloned().ok_or("Stack underflow")?;
                self.stack.push(value);
            }

            Opcode::CopyValue => {
                let value = self.pop()?;
                let (copied, allocations) = value.semantic_copy_with_allocations();
                #[cfg(not(feature = "std"))]
                if allocations > 0 {
                    self.cycle_gc.track_value(&copied);
                }
                self.stack.push(copied);
                self.allocations = self.allocations.wrapping_add(allocations);
            }

            // Local variable operations
            Opcode::LoadLocal => {
                let slot = self.read_u16()? as usize;
                let index = self.locals_base() + slot;

                // Extend locals if necessary
                while self.locals.len() <= index {
                    self.locals.push(Value::Null);
                }

                let value = self.locals.get(index).cloned().unwrap_or(Value::Null);
                self.stack.push(value);
            }

            Opcode::StoreLocal => {
                let slot = self.read_u16()? as usize;
                let index = self.locals_base() + slot;
                let value = self.pop()?;

                // Extend locals if necessary
                while self.locals.len() <= index {
                    self.locals.push(Value::Null);
                }

                self.locals[index] = value;
            }

            // Object operations
            Opcode::GetField => {
                let field_idx = self.read_u16()? as usize;
                let field_name = match self.program.constants.get(field_idx) {
                    Some(Value::String(s)) => s.clone(),
                    _ => return Err("Invalid field name constant".to_string()),
                };
                let object = self.pop()?;

                // Match by reference: borrowing the handle and cloning what we
                // need keeps the `_` arm's `object.type_name()` usable too.
                match &object {
                    Value::Object(obj) | Value::Struct(obj) => {
                        let value = obj
                            .borrow()
                            .get(&*field_name)
                            .cloned()
                            .unwrap_or(Value::Null);
                        self.stack.push(value);
                    }
                    _ => return Err(format!("Cannot get field from {}", object.type_name())),
                }
            }

            Opcode::SetField => {
                let field_idx = self.read_u16()? as usize;
                let field_name = match self.program.constants.get(field_idx) {
                    Some(Value::String(s)) => (**s).clone(),
                    _ => return Err("Invalid field name constant".to_string()),
                };
                let value = self.pop()?;
                let object = self.pop()?;

                match &object {
                    Value::Object(obj) | Value::Struct(obj) => {
                        obj.borrow_mut().insert(field_name, value);
                    }
                    _ => return Err(format!("Cannot set field on {}", object.type_name())),
                }
            }

            Opcode::NewObject => {
                let obj = Gc::new(GcCell::new(HashMap::new()));
                #[cfg(not(feature = "std"))]
                self.cycle_gc.track_object(&obj);
                self.note_allocation();
                self.stack.push(Value::Object(obj));
            }

            Opcode::NewStruct => {
                let obj = Gc::new(GcCell::new(HashMap::new()));
                #[cfg(not(feature = "std"))]
                self.cycle_gc.track_struct(&obj);
                self.note_allocation();
                self.stack.push(Value::Struct(obj));
            }

            Opcode::InterfaceBox => {
                let flags = self.read_u8()?;
                let method_count = self.read_u8()? as usize;
                let receiver = self.pop()?;
                let existing = match &receiver {
                    Value::Interface(interface) => Some(interface.clone()),
                    _ => None,
                };
                let mut methods = HashMap::with_capacity(method_count);
                for _ in 0..method_count {
                    let name_idx = self.read_u16()? as usize;
                    let name = match self.program.constants.get(name_idx) {
                        Some(Value::String(name)) => (**name).clone(),
                        _ => return Err("Invalid interface method name constant".to_string()),
                    };
                    let kind = self.read_u8()?;
                    let witness = match kind {
                        0 => match existing
                            .as_ref()
                            .and_then(|interface| interface.methods.get(&name))
                            .cloned()
                        {
                            Some(method) => method,
                            None => {
                                let value = match &receiver {
                                    Value::Object(object) | Value::Struct(object) => {
                                        object.borrow().get(&name).cloned().ok_or_else(|| {
                                            format!(
                                                "receiver does not provide interface method '{name}'"
                                            )
                                        })?
                                    }
                                    _ => {
                                        return Err(format!(
                                            "receiver does not provide interface method '{name}'"
                                        ));
                                    }
                                };
                                if !matches!(value, Value::Function(_) | Value::Closure(_)) {
                                    return Err(format!(
                                        "interface witness '{name}' is not callable"
                                    ));
                                }
                                InterfaceMethod::Value(value)
                            }
                        },
                        1 => InterfaceMethod::Value(Value::Function(self.read_u32()? as usize)),
                        2 => InterfaceMethod::Intrinsic(match self.read_u8()? {
                            0 => InterfaceIntrinsic::StringLen,
                            1 => InterfaceIntrinsic::ArrayLen,
                            2 => InterfaceIntrinsic::ArrayPush,
                            3 => InterfaceIntrinsic::ArrayPop,
                            _ => return Err("Invalid interface intrinsic method".to_string()),
                        }),
                        3 => match &receiver {
                            Value::Interface(interface) => {
                                interface.methods.get(&name).cloned().ok_or_else(|| {
                                    format!("receiver does not provide interface method '{name}'")
                                })?
                            }
                            Value::String(_) if name == "len" => {
                                InterfaceMethod::Intrinsic(InterfaceIntrinsic::StringLen)
                            }
                            Value::Array(_) if name == "len" => {
                                InterfaceMethod::Intrinsic(InterfaceIntrinsic::ArrayLen)
                            }
                            Value::Array(_) if name == "push" => {
                                InterfaceMethod::Intrinsic(InterfaceIntrinsic::ArrayPush)
                            }
                            Value::Array(_) if name == "pop" => {
                                InterfaceMethod::Intrinsic(InterfaceIntrinsic::ArrayPop)
                            }
                            Value::Object(object) | Value::Struct(object) => {
                                let value =
                                    object.borrow().get(&name).cloned().ok_or_else(|| {
                                        format!(
                                            "receiver does not provide interface method '{name}'"
                                        )
                                    })?;
                                if !matches!(value, Value::Function(_) | Value::Closure(_)) {
                                    return Err(format!(
                                        "interface witness '{name}' is not callable"
                                    ));
                                }
                                InterfaceMethod::Value(value)
                            }
                            _ => {
                                return Err(format!(
                                    "erased receiver cannot provide interface method '{name}'"
                                ));
                            }
                        },
                        _ => return Err("Invalid interface witness kind".to_string()),
                    };
                    methods.insert(name, witness);
                }

                if let Some(interface) = existing {
                    if methods
                        .keys()
                        .any(|name| !interface.methods.contains_key(name))
                    {
                        return Err("interface value is missing a required method".to_string());
                    }
                    self.stack.push(Value::Interface(interface));
                } else if matches!(&receiver, Value::Null) {
                    // Optional interface values use the same representation as
                    // their payload at runtime; null remains the empty option.
                    self.stack.push(Value::Null);
                } else {
                    let receiver = if flags & 1 != 0 {
                        let (receiver, allocations) = receiver.semantic_copy_with_allocations();
                        #[cfg(not(feature = "std"))]
                        if allocations > 0 {
                            self.cycle_gc.track_value(&receiver);
                        }
                        self.allocations = self.allocations.wrapping_add(allocations);
                        receiver
                    } else {
                        receiver
                    };
                    let iface = Gc::new(InterfaceData { receiver, methods });
                    #[cfg(not(feature = "std"))]
                    self.cycle_gc.track_interface(&iface);
                    self.note_allocation();
                    self.stack.push(Value::Interface(iface));
                }
            }

            // Array operations
            Opcode::NewArray => {
                let elements = allocate_null_collection("Array", self.pop()?)?;
                let arr = Gc::new(GcCell::new(elements));
                #[cfg(not(feature = "std"))]
                self.cycle_gc.track_array(&arr);
                self.note_allocation();
                self.stack.push(Value::Array(arr));
            }

            Opcode::NewTuple => {
                let elements = allocate_null_collection("Tuple", self.pop()?)?;
                let tuple = Gc::new(GcCell::new(TupleData::initializing(elements)));
                #[cfg(not(feature = "std"))]
                self.cycle_gc.track_tuple(&tuple);
                self.note_allocation();
                self.stack.push(Value::Tuple(tuple));
            }

            Opcode::ArrayGet => {
                let index = self.pop()?;
                let array = self.pop()?;

                match (&array, &index) {
                    (Value::Array(arr), Value::Int(idx)) => {
                        if *idx < 0 {
                            return Err("Index out of bounds: negative index".to_string());
                        }
                        let idx = *idx as usize;
                        let value = arr
                            .borrow()
                            .get(idx)
                            .cloned()
                            .ok_or_else(|| "Index out of bounds".to_string())?;
                        self.stack.push(value);
                    }
                    (Value::Tuple(tuple), Value::Int(idx)) => {
                        if *idx < 0 {
                            return Err("Index out of bounds: negative index".to_string());
                        }
                        let idx = *idx as usize;
                        let value = tuple
                            .borrow()
                            .elements
                            .get(idx)
                            .cloned()
                            .ok_or_else(|| "Index out of bounds".to_string())?;
                        self.stack.push(value);
                    }
                    (Value::String(s), Value::Int(idx)) => {
                        if *idx < 0 {
                            return Err("Index out of bounds: negative index".to_string());
                        }
                        let idx = *idx as usize;
                        let value = s
                            .chars()
                            .nth(idx)
                            .map(|c| Value::String(Rc::new(c.to_string())))
                            .ok_or_else(|| "Index out of bounds".to_string())?;
                        self.stack.push(value);
                    }
                    // Support object indexing with string keys (for JSON objects)
                    (Value::Object(obj) | Value::Struct(obj), Value::String(key)) => {
                        let value = obj.borrow().get(&**key).cloned().unwrap_or(Value::Null);
                        self.stack.push(value);
                    }
                    _ => return Err("Invalid array/index types".to_string()),
                }
            }

            Opcode::ArraySet => {
                let value = self.pop()?;
                let index = self.pop()?;
                let array = self.pop()?;

                match (&array, &index) {
                    (Value::Array(arr), Value::Int(idx)) => {
                        if *idx < 0 {
                            return Err("Array index out of bounds: negative index".to_string());
                        }
                        let idx = *idx as usize;
                        let mut arr = arr.borrow_mut();
                        if idx >= arr.len() {
                            return Err(format!(
                                "Array index out of bounds: {} (len={})",
                                idx,
                                arr.len()
                            ));
                        }
                        arr[idx] = value;
                    }
                    _ => return Err("Invalid array/index types".to_string()),
                }
            }

            Opcode::TupleSet => {
                let value = self.pop()?;
                let index = self.pop()?;
                let tuple = self.pop()?;

                match (&tuple, &index) {
                    (Value::Tuple(tuple), Value::Int(idx)) => {
                        if *idx < 0 {
                            return Err("Tuple index out of bounds: negative index".to_string());
                        }
                        let idx = *idx as usize;
                        let mut tuple = tuple.borrow_mut();
                        if idx >= tuple.elements.len() {
                            return Err(format!(
                                "Tuple index out of bounds: {} (len={})",
                                idx,
                                tuple.elements.len()
                            ));
                        }
                        let Some(expected) = tuple.next_initializer else {
                            return Err(
                                "TupleSet is only valid while constructing a tuple".to_string()
                            );
                        };
                        if idx != expected {
                            return Err(format!(
                                "Tuple elements must be initialized in order: expected index {expected}, got {idx}"
                            ));
                        }
                        tuple.elements[idx] = value;
                        tuple.next_initializer =
                            (expected + 1 < tuple.elements.len()).then_some(expected + 1);
                    }
                    _ => return Err("Invalid tuple/index types".to_string()),
                }
            }

            Opcode::ArrayLen => {
                let array = self.pop()?;
                let len = match &array {
                    Value::Array(arr) => arr.borrow().len() as i64,
                    Value::Tuple(tuple) => tuple.borrow().elements.len() as i64,
                    Value::Object(obj) => obj.borrow().len() as i64,
                    Value::String(s) => s.len() as i64,
                    _ => return Err("Cannot get length of non-sized value".to_string()),
                };
                self.stack.push(Value::Int(len));
            }

            Opcode::ArrayPush => {
                let value = self.pop()?;
                let array = self.pop()?;
                match &array {
                    Value::Array(arr) => {
                        let mut arr = arr.borrow_mut();
                        if arr.len() >= MAX_COLLECTION_ELEMENTS {
                            return Err(format!(
                                "Array size exceeds VM collection limit of {MAX_COLLECTION_ELEMENTS} elements"
                            ));
                        }
                        arr.try_reserve_exact(1).map_err(|_| {
                            format!(
                                "Array allocation failed while growing to {} elements",
                                arr.len() + 1
                            )
                        })?;
                        arr.push(value);
                    }
                    _ => return Err("Cannot push to non-array".to_string()),
                }
            }

            Opcode::ArrayPop => {
                let array = self.pop()?;
                match &array {
                    Value::Array(arr) => {
                        let value = arr.borrow_mut().pop().unwrap_or(Value::Null);
                        self.stack.push(value);
                    }
                    _ => return Err("Cannot pop from non-array".to_string()),
                }
            }

            // Closure operations
            Opcode::MakeClosure => {
                let code_offset = self.read_u32()? as usize;
                let capture_count = self.read_u8()? as usize;

                // The captured values are the top `capture_count` operand-stack
                // slots in declaration order; drain them in one move.
                let start = self.stack_top_start(capture_count)?;
                let captures: Vec<Value> = self.stack.drain(start..).collect();

                let closure = Gc::new(ClosureData {
                    code_offset,
                    captures,
                });
                #[cfg(not(feature = "std"))]
                self.cycle_gc.track_closure(&closure);
                self.note_allocation();
                self.stack.push(Value::Closure(closure));
            }

            Opcode::LoadCapture => {
                let capture_idx = self.read_u8()? as usize;

                // Get captures from current call frame
                if let Some(frame) = self.call_stack.last() {
                    if let Some(ref closure) = frame.captures {
                        if capture_idx < closure.captures.len() {
                            self.stack.push(closure.captures[capture_idx].clone());
                        } else {
                            return Err(format!("Capture index {} out of bounds", capture_idx));
                        }
                    } else {
                        return Err("LoadCapture outside of closure".to_string());
                    }
                } else {
                    return Err("LoadCapture with no call frame".to_string());
                }
            }

            _ => unreachable!("execute_memory called with non-memory opcode"),
        }
        Ok(None)
    }

    /// Arithmetic operations.
    #[inline(always)]
    fn execute_arithmetic(&mut self, opcode: Opcode) -> Result<Option<i32>, String> {
        match opcode {
            // Arithmetic operations
            Opcode::Add => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match (&a, &b) {
                    (Value::Int(a), Value::Int(b)) => Value::Int(a.wrapping_add(*b)),
                    (Value::Float(a), Value::Float(b)) => Value::Float(a + b),
                    (Value::Int(a), Value::Float(b)) => Value::Float(*a as f64 + b),
                    (Value::Float(a), Value::Int(b)) => Value::Float(a + *b as f64),
                    (Value::String(a), Value::String(b)) => {
                        Value::String(Rc::new(format!("{}{}", a, b)))
                    }
                    (Value::String(a), b) => Value::String(Rc::new(format!("{}{}", a, b))),
                    (a, Value::String(b)) => Value::String(Rc::new(format!("{}{}", a, b))),
                    _ => {
                        return Err(format!(
                            "Cannot add {} and {}",
                            a.type_name(),
                            b.type_name()
                        ))
                    }
                };
                self.stack.push(result);
            }

            Opcode::Sub => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match (&a, &b) {
                    (Value::Int(a), Value::Int(b)) => Value::Int(a.wrapping_sub(*b)),
                    (Value::Float(a), Value::Float(b)) => Value::Float(a - b),
                    (Value::Int(a), Value::Float(b)) => Value::Float(*a as f64 - b),
                    (Value::Float(a), Value::Int(b)) => Value::Float(a - *b as f64),
                    _ => {
                        return Err(format!(
                            "Cannot subtract {} from {}",
                            b.type_name(),
                            a.type_name()
                        ))
                    }
                };
                self.stack.push(result);
            }

            Opcode::Mul => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match (&a, &b) {
                    (Value::Int(a), Value::Int(b)) => Value::Int(a.wrapping_mul(*b)),
                    (Value::Float(a), Value::Float(b)) => Value::Float(a * b),
                    (Value::Int(a), Value::Float(b)) => Value::Float(*a as f64 * b),
                    (Value::Float(a), Value::Int(b)) => Value::Float(a * *b as f64),
                    _ => {
                        return Err(format!(
                            "Cannot multiply {} and {}",
                            a.type_name(),
                            b.type_name()
                        ))
                    }
                };
                self.stack.push(result);
            }

            Opcode::Div => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match (&a, &b) {
                    (Value::Int(a), Value::Int(b)) => {
                        if *b == 0 {
                            return Err("Division by zero".to_string());
                        }
                        Value::Int(a.wrapping_div(*b))
                    }
                    (Value::Float(a), Value::Float(b)) => Value::Float(a / b),
                    (Value::Int(a), Value::Float(b)) => Value::Float(*a as f64 / b),
                    (Value::Float(a), Value::Int(b)) => Value::Float(a / *b as f64),
                    _ => {
                        return Err(format!(
                            "Cannot divide {} by {}",
                            a.type_name(),
                            b.type_name()
                        ))
                    }
                };
                self.stack.push(result);
            }

            Opcode::Mod => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match (&a, &b) {
                    (Value::Int(a), Value::Int(b)) => {
                        if *b == 0 {
                            return Err("Modulo by zero".to_string());
                        }
                        Value::Int(a.wrapping_rem(*b))
                    }
                    (Value::Float(a), Value::Float(b)) => Value::Float(a % b),
                    (Value::Int(a), Value::Float(b)) => {
                        if *b == 0.0 {
                            return Err("Modulo by zero".to_string());
                        }
                        Value::Float(*a as f64 % b)
                    }
                    (Value::Float(a), Value::Int(b)) => {
                        if *b == 0 {
                            return Err("Modulo by zero".to_string());
                        }
                        Value::Float(a % *b as f64)
                    }
                    _ => {
                        return Err(format!(
                            "Cannot modulo {} by {}",
                            a.type_name(),
                            b.type_name()
                        ))
                    }
                };
                self.stack.push(result);
            }

            Opcode::Neg => {
                let a = self.pop()?;
                let result = match a {
                    Value::Int(n) => Value::Int(n.wrapping_neg()),
                    Value::Float(f) => Value::Float(-f),
                    _ => return Err(format!("Cannot negate {}", a.type_name())),
                };
                self.stack.push(result);
            }

            Opcode::Pow => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match (&a, &b) {
                    (Value::Int(base), Value::Int(exp)) => {
                        if *exp < 0 {
                            return Err("Negative exponent not supported for integers".to_string());
                        }
                        Value::Int(base.wrapping_pow(*exp as u32))
                    }
                    (Value::Float(base), Value::Float(exp)) => {
                        Value::Float(math::powf(*base, *exp))
                    }
                    (Value::Int(base), Value::Float(exp)) => {
                        Value::Float(math::powf(*base as f64, *exp))
                    }
                    (Value::Float(base), Value::Int(exp)) => {
                        Value::Float(math::powi(*base, *exp as i32))
                    }
                    _ => {
                        return Err(format!(
                            "Cannot compute power of {} ^ {}",
                            a.type_name(),
                            b.type_name()
                        ))
                    }
                };
                self.stack.push(result);
            }

            _ => unreachable!("execute_arithmetic called with non-arithmetic opcode"),
        }
        Ok(None)
    }

    /// Comparison, logical and bitwise operations.
    #[inline(always)]
    fn execute_comparison(&mut self, opcode: Opcode) -> Result<Option<i32>, String> {
        match opcode {
            // Comparison operations
            Opcode::Eq => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = self.values_equal(&a, &b);
                self.stack.push(Value::Bool(result));
            }

            Opcode::Ne => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = !self.values_equal(&a, &b);
                self.stack.push(Value::Bool(result));
            }

            Opcode::Lt => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match self.compare_values(&a, &b) {
                    Ok(ord) => ord < 0,
                    Err(_) => false, // NaN is unordered
                };
                self.stack.push(Value::Bool(result));
            }

            Opcode::Le => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match self.compare_values(&a, &b) {
                    Ok(ord) => ord <= 0,
                    Err(_) => false, // NaN is unordered
                };
                self.stack.push(Value::Bool(result));
            }

            Opcode::Gt => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match self.compare_values(&a, &b) {
                    Ok(ord) => ord > 0,
                    Err(_) => false, // NaN is unordered
                };
                self.stack.push(Value::Bool(result));
            }

            Opcode::Ge => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = match self.compare_values(&a, &b) {
                    Ok(ord) => ord >= 0,
                    Err(_) => false, // NaN is unordered
                };
                self.stack.push(Value::Bool(result));
            }

            // Logical operations
            Opcode::And => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = a.is_truthy() && b.is_truthy();
                self.stack.push(Value::Bool(result));
            }

            Opcode::Or => {
                let b = self.pop()?;
                let a = self.pop()?;
                let result = a.is_truthy() || b.is_truthy();
                self.stack.push(Value::Bool(result));
            }

            Opcode::Not => {
                let a = self.pop()?;
                let result = !a.is_truthy();
                self.stack.push(Value::Bool(result));
            }

            // Bitwise operations
            Opcode::BitAnd => {
                let b = self.pop()?;
                let a = self.pop()?;
                match (a, b) {
                    (Value::Int(x), Value::Int(y)) => self.stack.push(Value::Int(x & y)),
                    _ => return Err("Bitwise AND requires integer operands".to_string()),
                }
            }

            Opcode::BitOr => {
                let b = self.pop()?;
                let a = self.pop()?;
                match (a, b) {
                    (Value::Int(x), Value::Int(y)) => self.stack.push(Value::Int(x | y)),
                    _ => return Err("Bitwise OR requires integer operands".to_string()),
                }
            }

            Opcode::BitXor => {
                let b = self.pop()?;
                let a = self.pop()?;
                match (a, b) {
                    (Value::Int(x), Value::Int(y)) => self.stack.push(Value::Int(x ^ y)),
                    _ => return Err("Bitwise XOR requires integer operands".to_string()),
                }
            }

            Opcode::BitNot => {
                let a = self.pop()?;
                match a {
                    Value::Int(x) => self.stack.push(Value::Int(!x)),
                    _ => return Err("Bitwise NOT requires integer operand".to_string()),
                }
            }

            Opcode::Shl => {
                let b = self.pop()?;
                let a = self.pop()?;
                match (a, b) {
                    (Value::Int(x), Value::Int(y)) => {
                        self.stack.push(Value::Int(x << ((y as u32).min(63))))
                    }
                    _ => return Err("Shift left requires integer operands".to_string()),
                }
            }

            Opcode::Shr => {
                let b = self.pop()?;
                let a = self.pop()?;
                match (a, b) {
                    (Value::Int(x), Value::Int(y)) => {
                        // Arithmetic right shift (preserves sign)
                        self.stack.push(Value::Int(x >> ((y as u32).min(63))))
                    }
                    _ => return Err("Shift right requires integer operands".to_string()),
                }
            }

            Opcode::UShr => {
                let b = self.pop()?;
                let a = self.pop()?;
                match (a, b) {
                    (Value::Int(x), Value::Int(y)) => {
                        // Logical right shift (zero-fill)
                        let result = ((x as u64) >> ((y as u32).min(63))) as i64;
                        self.stack.push(Value::Int(result))
                    }
                    _ => {
                        return Err("Unsigned shift right requires integer operands".to_string());
                    }
                }
            }

            _ => unreachable!("execute_comparison called with non-comparison opcode"),
        }
        Ok(None)
    }

    /// Enter a function or closure call, handling both normal calls (`Call`,
    /// `InterfaceCall`) and tail calls (`TailCall`).
    ///
    /// Arguments are already on the operand stack in declaration order
    /// (`arg_count` slots) and are drained directly into `self.locals`.
    pub(super) fn enter_call(
        &mut self,
        callee: &Value,
        arg_count: usize,
        tail: bool,
    ) -> Result<(), String> {
        let context = if tail { "tail-call" } else { "call" };
        let (raw_offset, captures) = match callee {
            Value::Function(code_offset) => (*code_offset, None),
            Value::Closure(closure_data) => (closure_data.code_offset, Some(closure_data.clone())),
            _ => return Err(format!("Cannot {context} {}", callee.type_name())),
        };
        let code_offset = self.validate_code_offset(raw_offset, context)?;

        if tail {
            let start = self.stack_top_start(arg_count)?;
            // Reuse the current frame: overwrite locals and jump.
            // The callee's Return will return to our caller.
            let locals_base = self.locals_base();
            self.locals.truncate(locals_base);
            self.locals.extend(self.stack.drain(start..));
            if let Some(frame) = self.call_stack.last_mut() {
                frame.captures = captures;
                frame.func_offset = code_offset;
                frame.local_count = arg_count;
            }
        } else {
            self.check_call_depth()?;
            let start = self.stack_top_start(arg_count)?;
            let frame = CallFrame {
                func_offset: code_offset,
                return_addr: self.ip,
                locals_base: self.locals.len(),
                local_count: arg_count,
                stack_base: start,
                captures,
            };
            self.call_stack.push(frame);
            self.locals.extend(self.stack.drain(start..));
        }

        self.ip = code_offset;
        Ok(())
    }

    /// Control flow, function calls and program halt.
    #[inline(always)]
    fn execute_control_flow(&mut self, opcode: Opcode) -> Result<Option<i32>, String> {
        match opcode {
            // Control flow
            Opcode::Jump => {
                let offset = self.read_i32()?;
                self.ip = self.compute_jump_target(offset)?;
            }

            Opcode::JumpIfTrue => {
                let offset = self.read_i32()?;
                let condition = self.pop()?;
                if condition.is_truthy() {
                    self.ip = self.compute_jump_target(offset)?;
                }
            }

            Opcode::JumpIfFalse => {
                let offset = self.read_i32()?;
                let condition = self.pop()?;
                if !condition.is_truthy() {
                    self.ip = self.compute_jump_target(offset)?;
                }
            }

            // Function operations
            Opcode::InterfaceCall => {
                let method_idx = self.read_u16()? as usize;
                let arg_count = self.read_u8()? as usize;
                let method_name = match self.program.constants.get(method_idx) {
                    Some(Value::String(name)) => (**name).clone(),
                    _ => return Err("Invalid interface method name constant".to_string()),
                };
                let start = self.stack_top_start(arg_count + 1)?;
                let interface = self.stack.get(start).cloned().ok_or("Stack underflow")?;
                let Value::Interface(interface) = interface else {
                    return Err(format!(
                        "Cannot call interface method on {}",
                        interface.type_name()
                    ));
                };
                let method = interface
                    .methods
                    .get(&method_name)
                    .cloned()
                    .ok_or_else(|| format!("interface has no method '{method_name}'"))?;
                match &method {
                    InterfaceMethod::Value(callee) => {
                        self.stack[start] = interface.receiver.clone();
                        self.enter_call(callee, arg_count + 1, false)?;
                    }
                    InterfaceMethod::Intrinsic(intrinsic) => {
                        let arguments: Vec<Value> = self.stack.drain(start..).collect();
                        let receiver = interface.receiver.clone();
                        let explicit = &arguments[1..];
                        let result = match intrinsic {
                            InterfaceIntrinsic::StringLen if explicit.is_empty() => {
                                match receiver {
                                    Value::String(value) => {
                                        // `len` on a string is a byte count
                                        // (matching `len()`, the docs, and the
                                        // native backend), not a scalar count.
                                        Value::Int(value.len() as i64)
                                    }
                                    _ => {
                                        return Err("interface string len receiver is not a string"
                                            .to_string())
                                    }
                                }
                            }
                            InterfaceIntrinsic::ArrayLen if explicit.is_empty() => match receiver {
                                Value::Array(array) => Value::Int(array.borrow().len() as i64),
                                _ => {
                                    return Err(
                                        "interface array len receiver is not an array".to_string()
                                    )
                                }
                            },
                            InterfaceIntrinsic::ArrayPush if explicit.len() == 1 => {
                                match receiver {
                                    Value::Array(array) => {
                                        if array.borrow().len() >= MAX_COLLECTION_ELEMENTS {
                                            return Err("Array size exceeds VM collection limit"
                                                .to_string());
                                        }
                                        array.borrow_mut().push(explicit[0].clone());
                                        Value::Null
                                    }
                                    _ => {
                                        return Err("interface array push receiver is not an array"
                                            .to_string())
                                    }
                                }
                            }
                            InterfaceIntrinsic::ArrayPop if explicit.is_empty() => match receiver {
                                Value::Array(array) => {
                                    array.borrow_mut().pop().unwrap_or(Value::Null)
                                }
                                _ => {
                                    return Err(
                                        "interface array pop receiver is not an array".to_string()
                                    )
                                }
                            },
                            _ => return Err("invalid interface intrinsic arguments".to_string()),
                        };
                        self.stack.push(result);
                    }
                }
            }
            Opcode::Call => {
                let arg_count = self.read_u8()? as usize;
                let callee = self.pop()?;
                self.enter_call(&callee, arg_count, false)?;
            }

            Opcode::TailCall => {
                let arg_count = self.read_u8()? as usize;
                let callee = self.pop()?;
                self.enter_call(&callee, arg_count, true)?;
            }

            Opcode::CallHost => {
                let const_idx = self.read_u16()? as usize;
                let arg_count = self.read_u8()? as usize;
                let symbol_name = match self.program.constants.get(const_idx) {
                    Some(Value::String(name)) => (**name).clone(),
                    _ => {
                        return Err(format!("Invalid host symbol constant index: {}", const_idx));
                    }
                };
                let start = self.stack_top_start(arg_count)?;
                let args: Vec<Value> = self.stack.drain(start..).collect();
                let handler = self
                    .host_registry
                    .get(&symbol_name)
                    .ok_or_else(|| format!("Unregistered host function: '{}'", symbol_name))?;
                let result = handler.invoke(&symbol_name, self, &args)?;
                self.push_tracked(result);
            }

            Opcode::Return => {
                let return_value = self.pop().unwrap_or(Value::Null);

                if let Some(frame) = self.call_stack.pop() {
                    // Clean up locals
                    self.locals.truncate(frame.locals_base);
                    // Truncate stack to frame's stack base (discard any leftovers)
                    self.stack.truncate(frame.stack_base);
                    // Restore instruction pointer
                    self.ip = frame.return_addr;
                    // Push return value
                    self.stack.push(return_value);
                } else {
                    // Top-level return: the fiber body has run to completion.
                    if self.fiber_mode {
                        let finishing = self.scheduler.current;
                        if finishing == Some(self.main_fiber_id) {
                            // Preserve main's top-level locals/stack before
                            // child fibers load their own state so they can be
                            // restored once the scheduler finishes.
                            self.save_fiber_state();
                        }
                        self.scheduler.finish_current(return_value);
                        if finishing == Some(self.main_fiber_id) {
                            self.main_exit_code = 0;
                        }
                        // Fall back to the outer scheduler loop to pick the
                        // next runnable fiber (current is now None).
                        return Ok(None);
                    }
                    return Ok(Some(0));
                }
            }

            Opcode::Halt => {
                return Ok(Some(0));
            }

            _ => unreachable!("execute_control_flow called with non-control-flow opcode"),
        }
        Ok(None)
    }

    /// Type test and cast operations.
    #[inline(always)]
    fn execute_type(&mut self, opcode: Opcode) -> Result<Option<i32>, String> {
        match opcode {
            // Type operations
            Opcode::TypeIs => {
                let type_id = self.read_u8()?;
                let value = self.pop()?;
                let matches = value_matches_type_id(&value, type_id);
                self.stack.push(Value::Bool(matches));
            }

            Opcode::Cast => {
                let type_id = self.read_u8()?;
                let value = self.pop()?;
                validate_runtime_cast(&value, type_id)?;
                let result = match type_id {
                    // Cast to int.
                    2 => match &value {
                        Value::Int(n) => Value::Int(*n),
                        Value::Float(f) => Value::Int(*f as i64),
                        Value::Bool(b) => Value::Int(if *b { 1 } else { 0 }),
                        Value::String(s) => Value::Int(s.parse().unwrap_or(0)),
                        _ => Value::Int(0),
                    },
                    // Cast to float
                    3 => match &value {
                        Value::Int(n) => Value::Float(*n as f64),
                        Value::Float(f) => Value::Float(*f),
                        Value::Bool(b) => Value::Float(if *b { 1.0 } else { 0.0 }),
                        Value::String(s) => Value::Float(s.parse().unwrap_or(0.0)),
                        _ => Value::Float(0.0),
                    },
                    // Cast to string
                    4 => Value::String(Rc::new(value.to_string())),
                    // Cast to bool
                    1 => Value::Bool(value.is_truthy()),
                    _ => value,
                };
                self.stack.push(result);
            }

            Opcode::InterfaceIs => {
                let source_type = self.read_u8()?;
                let method_count = self.read_u8()? as usize;
                let value = self.pop()?;
                let mut matches = match &value {
                    Value::Interface(_) => true,
                    _ if source_type != u8::MAX => value_matches_type_id(&value, source_type),
                    _ => true,
                };
                for _ in 0..method_count {
                    let name_idx = self.read_u16()? as usize;
                    let name = match self.program.constants.get(name_idx) {
                        Some(Value::String(name)) => (**name).clone(),
                        _ => return Err("Invalid interface method name constant".to_string()),
                    };
                    let kind = self.read_u8()?;
                    let witness_matches = match kind {
                        0 => match &value {
                            Value::Interface(interface) => interface.methods.contains_key(&name),
                            Value::Object(object) | Value::Struct(object) => {
                                object.borrow().get(&name).is_some_and(|value| {
                                    matches!(value, Value::Function(_) | Value::Closure(_))
                                })
                            }
                            _ => false,
                        },
                        1 => source_type != u8::MAX,
                        2 => match self.read_u8()? {
                            0 => matches!(value, Value::String(_)),
                            1..=3 => matches!(value, Value::Array(_)),
                            _ => false,
                        },
                        3 => match &value {
                            Value::Interface(interface) => interface.methods.contains_key(&name),
                            Value::String(_) => name == "len",
                            Value::Array(_) => matches!(name.as_str(), "len" | "push" | "pop"),
                            Value::Object(object) | Value::Struct(object) => {
                                object.borrow().get(&name).is_some_and(|value| {
                                    matches!(value, Value::Function(_) | Value::Closure(_))
                                })
                            }
                            _ => false,
                        },
                        _ => return Err("Invalid interface witness kind".to_string()),
                    };
                    matches &= witness_matches;
                }
                self.stack.push(Value::Bool(matches));
            }

            _ => unreachable!("execute_type called with non-type opcode"),
        }
        Ok(None)
    }

    /// System operations (print and syscall dispatch).
    #[inline(always)]
    fn execute_system(&mut self, opcode: Opcode) -> Result<Option<i32>, String> {
        match opcode {
            // System operations
            Opcode::Print | Opcode::Println => {
                let value = self.pop()?;
                let output_str = render_output_value(&value)?;
                let newline = opcode == Opcode::Println;

                if self.capture_output {
                    self.capture_output_chunk(&output_str, newline)?;
                }

                // Stream one exact chunk per source-level output call.
                if let Some(ref mut callback) = self.output_callback {
                    if newline {
                        let mut chunk = output_str.clone();
                        chunk.try_reserve(1).map_err(|_| {
                            "output callback allocation exceeded available memory".to_string()
                        })?;
                        chunk.push('\n');
                        callback(&chunk);
                    } else {
                        callback(&output_str);
                    }
                }

                if !self.capture_output {
                    if newline {
                        self.runtime.println_str(&output_str);
                    } else {
                        self.runtime.print_str(&output_str);
                    }
                }
            }

            Opcode::Assert => match self.pop()? {
                Value::Bool(true) => {}
                Value::Bool(false) => return Err("assertion failed".to_string()),
                value => return Err(format!("assert expects bool, got {}", value.type_name())),
            },

            Opcode::Collect => {
                // The `collect()` builtin. We are at an opcode-dispatch boundary:
                // every `execute_*` handler releases its `GcCell` borrows before
                // returning, so no interior-mutability guard is alive here and it
                // is sound to run a collection (see the "never collect while a
                // GcCell is borrowed" invariant documented at the main loop).
                self.collect_garbage();
                self.stack.push(Value::Null);
            }

            Opcode::Syscall => {
                let syscall_num = self.read_u8()?;
                self.handle_syscall(syscall_num)?;
                if self.exit_requested {
                    return Ok(Some(self.main_exit_code));
                }
            }

            _ => unreachable!("execute_system called with non-system opcode"),
        }
        Ok(None)
    }

    /// Fiber and channel operations.
    ///
    /// Kept together as a single unit so the scheduler/channel machinery can be
    /// evolved cohesively by later work.
    #[inline(always)]
    fn execute_fiber_channel(&mut self, opcode: Opcode) -> Result<Option<i32>, String> {
        match opcode {
            // Fiber operations
            Opcode::Spawn => {
                let code_offset = self.read_u32()? as usize;
                let code_offset = self.validate_code_offset(code_offset, "spawn")?;
                let arg_count = self.read_u8()? as usize;

                // Collect arguments from stack
                let mut args = Vec::with_capacity(arg_count);
                for _ in 0..arg_count {
                    args.push(self.pop()?);
                }
                args.reverse();

                // Create new fiber
                let fiber_id = self.scheduler.spawn_with_args(code_offset, args);
                self.stack.push(Value::Fiber(fiber_id));
            }

            Opcode::Yield => {
                // In non-fiber mode, yield is a no-op
                if self.fiber_mode {
                    // Save the running fiber's state, then park it. Leaving
                    // current == None hands control back to the outer
                    // scheduler loop in run(), which selects the next fiber.
                    self.save_fiber_state();
                    self.scheduler.yield_current();
                }
            }

            Opcode::FiberId => {
                let id = self.scheduler.current.unwrap_or(0);
                self.stack.push(Value::Int(id as i64));
            }

            // Channel operations
            Opcode::ChanNew => {
                let capacity = self.pop()?;
                let capacity = match capacity {
                    Value::Int(n) => usize::try_from(n)
                        .map_err(|_| "Channel capacity must be non-negative".to_string())?,
                    _ => return Err("Channel capacity must be an integer".to_string()),
                };
                let channel_id = self.scheduler.create_channel(capacity)?;
                self.stack.push(Value::Channel(channel_id));
            }

            Opcode::ChanSend => {
                let value = self.pop()?;
                let channel = self.pop()?;

                match channel {
                    Value::Channel(channel_id) => {
                        if self.fiber_mode {
                            // Snapshot the resume state (ip is already past this
                            // instruction) into the current fiber before the
                            // send, in case it blocks and clears `current`.
                            let blocker = self.scheduler.current;
                            self.save_fiber_state();
                            match self.scheduler.channel_send(channel_id, value) {
                                Ok(true) => {
                                    // Sent immediately; this fiber keeps running,
                                    // so discard the snapshot by reloading it.
                                    if blocker.is_some() {
                                        self.load_fiber_state();
                                    }
                                }
                                Ok(false) => {
                                    // Blocked: channel_send cleared `current`.
                                    // The outer scheduler loop resumes the next
                                    // runnable fiber.
                                }
                                Err(e) => return Err(e),
                            }
                        } else {
                            return Err("Channel send requires fiber mode".to_string());
                        }
                    }
                    _ => return Err("Cannot send on non-channel".to_string()),
                }
            }

            Opcode::ChanRecv => {
                let channel = self.pop()?;

                match channel {
                    Value::Channel(channel_id) => {
                        if self.fiber_mode {
                            // Snapshot resume state before the receive in case it
                            // blocks and clears `current`.
                            let blocker = self.scheduler.current;
                            self.save_fiber_state();
                            match self.scheduler.channel_receive(channel_id) {
                                Ok(Some((value, ok))) => {
                                    // Got a value immediately; this fiber keeps
                                    // running. Restore our snapshot and push the
                                    // received pair onto it.
                                    if blocker.is_some() {
                                        self.load_fiber_state();
                                    }
                                    self.stack.push(value);
                                    self.stack.push(Value::Bool(ok));
                                }
                                Ok(None) => {
                                    // Blocked: channel_receive cleared `current`.
                                    // The outer scheduler loop resumes the next
                                    // runnable fiber. When this fiber is later
                                    // woken, the sender/closer has already pushed
                                    // (value, ok) onto its saved stack.
                                }
                                Err(e) => return Err(e),
                            }
                        } else {
                            return Err("Channel receive requires fiber mode".to_string());
                        }
                    }
                    _ => return Err("Cannot receive from non-channel".to_string()),
                }
            }

            Opcode::ChanClose => {
                let channel = self.pop()?;
                match channel {
                    Value::Channel(channel_id) => {
                        self.scheduler.close_channel(channel_id)?;
                    }
                    _ => return Err("Cannot close non-channel".to_string()),
                }
            }

            Opcode::Select => {
                return self.execute_select();
            }

            _ => unreachable!("execute_fiber_channel called with non-fiber/channel opcode"),
        }
        Ok(None)
    }
}

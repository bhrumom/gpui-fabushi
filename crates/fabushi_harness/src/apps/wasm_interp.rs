//! Zero-unsafe, zero-JIT deterministic WebAssembly MVP interpreter with strict fuel
//! and call-depth metering for portable `.fapp` logic plugins.

use super::wasm_runtime::{
    WASM_PAGE_BYTES, ValidatedWasmModule, WasmError, WasmExecutionResult, WasmSandboxBackend,
    WasmSandboxLimits, WasmVal, read_leb_i32_slice, read_leb_i64_slice, read_leb_u32_slice,
};

#[derive(Debug, Default)]
pub struct DeterministicWasmInterpreter;

impl WasmSandboxBackend for DeterministicWasmInterpreter {
    fn execute_export(
        &self,
        module: &ValidatedWasmModule,
        export_name: &str,
        args: &[WasmVal],
        limits: &WasmSandboxLimits,
    ) -> Result<WasmExecutionResult, WasmError> {
        let export = module
            .exports
            .iter()
            .find(|e| e.kind == 0 && e.name == export_name)
            .ok_or_else(|| WasmError::ExportNotFound {
                name: export_name.to_string(),
            })?;

        let mem_pages = module.initial_memory_pages;
        if mem_pages > limits.max_memory_pages {
            return Err(WasmError::MemoryBudgetExceeded {
                requested_pages: mem_pages,
                max_pages: limits.max_memory_pages,
            });
        }
        let memory_bytes = (mem_pages as usize).saturating_mul(WASM_PAGE_BYTES);
        let mut fuel_left = limits.fuel_budget;
        let values = eval_function(
            module,
            export.index as usize,
            args,
            &mut fuel_left,
            limits.fuel_budget,
            0,
            limits.max_call_depth,
        )?;
        Ok(WasmExecutionResult {
            values,
            fuel_consumed: limits.fuel_budget.saturating_sub(fuel_left),
            memory_bytes_allocated: memory_bytes,
        })
    }
}

fn eval_function(
    module: &ValidatedWasmModule,
    func_index: usize,
    args: &[WasmVal],
    fuel_left: &mut u64,
    fuel_limit: u64,
    depth: usize,
    max_depth: usize,
) -> Result<Vec<WasmVal>, WasmError> {
    if depth >= max_depth {
        return Err(WasmError::CallStackOverflow { max_depth });
    }
    if func_index < module.imported_func_count {
        return Err(WasmError::Trap {
            reason: "imported host function cannot be invoked in pure offline mode".to_string(),
        });
    }
    let defined_idx = func_index - module.imported_func_count;
    let type_idx = *module
        .defined_func_type_indices
        .get(defined_idx)
        .ok_or_else(|| WasmError::Trap {
            reason: format!("function index {func_index} out of bounds"),
        })? as usize;
    let sig = module
        .types
        .get(type_idx)
        .ok_or_else(|| WasmError::Trap {
            reason: format!("type index {type_idx} out of bounds"),
        })?;
    if args.len() != sig.params.len() {
        return Err(WasmError::ArgumentMismatch {
            name: format!("func#{func_index}"),
            expected: sig.params.len(),
            got: args.len(),
        });
    }
    let body = module
        .code_bodies
        .get(defined_idx)
        .ok_or_else(|| WasmError::Trap {
            reason: format!("missing code body for function {func_index}"),
        })?;

    let mut locals = Vec::with_capacity(args.len() + body.local_count);
    locals.extend_from_slice(args);
    locals.resize(args.len() + body.local_count, WasmVal::I32(0));

    let mut stack: Vec<WasmVal> = Vec::new();
    let code = &body.instructions;
    let mut pc = 0usize;
    let mut control_stack: Vec<(u8, usize)> = Vec::new(); // (kind: 0x02 block / 0x03 loop, loop_start_pc)

    while pc < code.len() {
        if *fuel_left == 0 {
            return Err(WasmError::FuelExhausted { fuel_limit });
        }
        *fuel_left -= 1;

        let op = code[pc];
        pc += 1;
        match op {
            0x00 => {
                return Err(WasmError::Trap {
                    reason: "unreachable instruction executed".to_string(),
                });
            }
            0x01 => {} // nop
            0x02 | 0x03 => {
                // block / loop with blocktype byte
                if pc >= code.len() {
                    return Err(WasmError::Trap {
                        reason: "truncated blocktype".to_string(),
                    });
                }
                pc += 1;
                control_stack.push((op, pc));
            }
            0x0B => {
                // end
                if control_stack.pop().is_none() {
                    break;
                }
            }
            0x0C => {
                // br depth
                let depth_u = read_leb_u32_slice(code, &mut pc)?;
                branch_to(&mut control_stack, depth_u as usize, code, &mut pc)?;
            }
            0x0D => {
                // br_if depth
                let depth_u = read_leb_u32_slice(code, &mut pc)?;
                let cond = pop_i32(&mut stack)?;
                if cond != 0 {
                    branch_to(&mut control_stack, depth_u as usize, code, &mut pc)?;
                }
            }
            0x0F => break, // return
            0x10 => {
                // call funcidx
                let callee = read_leb_u32_slice(code, &mut pc)? as usize;
                let callee_def = callee
                    .checked_sub(module.imported_func_count)
                    .ok_or_else(|| WasmError::Trap {
                        reason: "calling imported function unsupported in pure mode".to_string(),
                    })?;
                let callee_ty_idx = *module
                    .defined_func_type_indices
                    .get(callee_def)
                    .ok_or_else(|| WasmError::Trap {
                        reason: "callee index out of bounds".to_string(),
                    })? as usize;
                let callee_sig = &module.types[callee_ty_idx];
                if stack.len() < callee_sig.params.len() {
                    return Err(WasmError::Trap {
                        reason: "stack underflow on call".to_string(),
                    });
                }
                let start = stack.len() - callee_sig.params.len();
                let call_args = stack.split_off(start);
                let ret = eval_function(
                    module,
                    callee,
                    &call_args,
                    fuel_left,
                    fuel_limit,
                    depth + 1,
                    max_depth,
                )?;
                stack.extend(ret);
            }
            0x1A => {
                stack.pop().ok_or_else(|| WasmError::Trap {
                    reason: "stack underflow on drop".to_string(),
                })?;
            }
            0x1B => {
                let cond = pop_i32(&mut stack)?;
                let v2 = stack.pop().ok_or_else(|| WasmError::Trap {
                    reason: "stack underflow on select".to_string(),
                })?;
                let v1 = stack.pop().ok_or_else(|| WasmError::Trap {
                    reason: "stack underflow on select".to_string(),
                })?;
                stack.push(if cond != 0 { v1 } else { v2 });
            }
            0x20 => {
                let idx = read_leb_u32_slice(code, &mut pc)? as usize;
                let v = *locals.get(idx).ok_or_else(|| WasmError::Trap {
                    reason: "local.get out of bounds".to_string(),
                })?;
                stack.push(v);
            }
            0x21 => {
                let idx = read_leb_u32_slice(code, &mut pc)? as usize;
                let v = stack.pop().ok_or_else(|| WasmError::Trap {
                    reason: "stack underflow on local.set".to_string(),
                })?;
                let slot = locals.get_mut(idx).ok_or_else(|| WasmError::Trap {
                    reason: "local.set out of bounds".to_string(),
                })?;
                *slot = v;
            }
            0x22 => {
                let idx = read_leb_u32_slice(code, &mut pc)? as usize;
                let v = *stack.last().ok_or_else(|| WasmError::Trap {
                    reason: "stack underflow on local.tee".to_string(),
                })?;
                let slot = locals.get_mut(idx).ok_or_else(|| WasmError::Trap {
                    reason: "local.tee out of bounds".to_string(),
                })?;
                *slot = v;
            }
            0x41 => {
                let v = read_leb_i32_slice(code, &mut pc)?;
                stack.push(WasmVal::I32(v));
            }
            0x42 => {
                let v = read_leb_i64_slice(code, &mut pc)?;
                stack.push(WasmVal::I64(v));
            }
            0x45 => {
                let a = pop_i32(&mut stack)?;
                stack.push(WasmVal::I32(i32::from(a == 0)));
            }
            0x46..=0x4F => {
                let b = pop_i32(&mut stack)?;
                let a = pop_i32(&mut stack)?;
                let res = match op {
                    0x46 => a == b,
                    0x47 => a != b,
                    0x48 => a < b,
                    0x49 => (a as u32) < (b as u32),
                    0x4A => a > b,
                    0x4B => (a as u32) > (b as u32),
                    0x4C => a <= b,
                    0x4D => (a as u32) <= (b as u32),
                    0x4E => a >= b,
                    _ => (a as u32) >= (b as u32),
                };
                stack.push(WasmVal::I32(i32::from(res)));
            }
            0x6A..=0x78 => {
                let b = pop_i32(&mut stack)?;
                let a = pop_i32(&mut stack)?;
                let val = match op {
                    0x6A => a.wrapping_add(b),
                    0x6B => a.wrapping_sub(b),
                    0x6C => a.wrapping_mul(b),
                    0x6D => {
                        if b == 0 || (a == i32::MIN && b == -1) {
                            return Err(WasmError::Trap {
                                reason: "i32.div_s divide by zero or overflow".to_string(),
                            });
                        }
                        a.wrapping_div(b)
                    }
                    0x6E => {
                        if b == 0 {
                            return Err(WasmError::Trap {
                                reason: "i32.div_u divide by zero".to_string(),
                            });
                        }
                        ((a as u32) / (b as u32)) as i32
                    }
                    0x6F => {
                        if b == 0 {
                            return Err(WasmError::Trap {
                                reason: "i32.rem_s divide by zero".to_string(),
                            });
                        }
                        a.wrapping_rem(b)
                    }
                    0x71 => a & b,
                    0x72 => a | b,
                    0x73 => a ^ b,
                    0x74 => a.wrapping_shl(b as u32),
                    0x75 => a.wrapping_shr(b as u32),
                    0x76 => ((a as u32).wrapping_shr(b as u32)) as i32,
                    _ => return Err(WasmError::UnsupportedOpcode { opcode: op }),
                };
                stack.push(WasmVal::I32(val));
            }
            0x7C..=0x7E => {
                let b = pop_i64(&mut stack)?;
                let a = pop_i64(&mut stack)?;
                let val = match op {
                    0x7C => a.wrapping_add(b),
                    0x7D => a.wrapping_sub(b),
                    _ => a.wrapping_mul(b),
                };
                stack.push(WasmVal::I64(val));
            }
            other => return Err(WasmError::UnsupportedOpcode { opcode: other }),
        }
    }

    let wanted = sig.results.len();
    if stack.len() < wanted {
        return Err(WasmError::Trap {
            reason: format!("function returned fewer values than declared ({wanted})"),
        });
    }
    Ok(stack.split_off(stack.len() - wanted))
}

fn branch_to(
    control_stack: &mut Vec<(u8, usize)>,
    depth: usize,
    code: &[u8],
    pc: &mut usize,
) -> Result<(), WasmError> {
    if depth >= control_stack.len() {
        *pc = code.len();
        control_stack.clear();
        return Ok(());
    }
    let target_idx = control_stack.len() - 1 - depth;
    let (kind, start_pc) = control_stack[target_idx];
    if kind == 0x03 {
        // Loop branch jumps back to loop header keeping the loop frame on stack.
        control_stack.truncate(target_idx + 1);
        *pc = start_pc;
        Ok(())
    } else {
        // Block branch skips forward to matching `end` (`0x0B`).
        control_stack.truncate(target_idx);
        let mut nesting = depth + 1;
        while *pc < code.len() && nesting > 0 {
            let b = code[*pc];
            *pc += 1;
            match b {
                0x02 | 0x03 | 0x04 => {
                    if *pc < code.len() {
                        *pc += 1;
                    }
                    nesting += 1;
                }
                0x0B => nesting -= 1,
                0x0C | 0x0D | 0x10 | 0x20..=0x24 => {
                    let _ = read_leb_u32_slice(code, pc)?;
                }
                0x41 => {
                    let _ = read_leb_i32_slice(code, pc)?;
                }
                0x42 => {
                    let _ = read_leb_i64_slice(code, pc)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn pop_i32(stack: &mut Vec<WasmVal>) -> Result<i32, WasmError> {
    match stack.pop() {
        Some(WasmVal::I32(v)) => Ok(v),
        _ => Err(WasmError::Trap {
            reason: "expected i32 on operand stack".to_string(),
        }),
    }
}

fn pop_i64(stack: &mut Vec<WasmVal>) -> Result<i64, WasmError> {
    match stack.pop() {
        Some(WasmVal::I64(v)) => Ok(v),
        _ => Err(WasmError::Trap {
            reason: "expected i64 on operand stack".to_string(),
        }),
    }
}


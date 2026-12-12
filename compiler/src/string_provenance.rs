//! Conservative storage-origin analysis for String values in MIR.
//!
//! This pass deliberately distinguishes static literal bytes from heap-owned
//! values. Unknown origins are never treated as owned, so later cleanup code
//! cannot accidentally free a literal or an unclassified pointer.

use std::collections::HashMap;

use crate::mir::{InstructionKind, MirFunction, MirModule, MirType, ValueId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StringProvenance {
    /// Bytes live in the module's immutable literal storage.
    StaticLiteral,
    /// The value owns a heap allocation and must eventually be released or moved.
    Owned,
    /// The source binding has transferred its value.
    Moved,
    /// The origin could not be proven by this analysis.
    Unknown,
}

/// Infer the storage origin of each String-producing MIR value.
///
/// The analysis is intentionally conservative at control-flow boundaries:
/// bindings are tracked within a block, while parameters are known to be
/// owned-by-value. Values whose origin crosses a block without an explicit
/// ownership-preserving MIR operation remain Unknown until CFG dataflow is
/// implemented.
pub fn analyze_string_provenance(
    module: &MirModule,
    function: &MirFunction,
) -> HashMap<ValueId, StringProvenance> {
    use crate::mir::Terminator;

    let string_returning_functions = module
        .functions
        .iter()
        .filter(|candidate| candidate.return_type == MirType::String)
        .map(|candidate| candidate.name.as_str())
        .collect::<std::collections::HashSet<_>>();

    let block_count = function.blocks.len();
    let mut predecessors = vec![Vec::<usize>::new(); block_count];
    for block in &function.blocks {
        let from = block.id.0 as usize;
        if from >= block_count {
            continue;
        }
        match block.terminator.as_ref() {
            Some(Terminator::Jump(target)) => {
                let target = target.0 as usize;
                if target < block_count {
                    predecessors[target].push(from);
                }
            }
            Some(Terminator::Branch {
                then_block,
                else_block,
                ..
            }) => {
                for target in [then_block, else_block] {
                    let target = target.0 as usize;
                    if target < block_count && !predecessors[target].contains(&from) {
                        predecessors[target].push(from);
                    }
                }
            }
            _ => {}
        }
    }

    let mut incoming = vec![None::<HashMap<String, StringProvenance>>; block_count];
    let mut outgoing = vec![None::<HashMap<String, StringProvenance>>; block_count];
    let mut entry = HashMap::new();
    for parameter in &function.parameters {
        if parameter.ty == MirType::String {
            entry.insert(parameter.name.clone(), StringProvenance::Owned);
        }
    }
    if block_count > 0 {
        incoming[0] = Some(entry);
    }

    let mut values = HashMap::new();
    // The lattice is finite (four provenance states per binding). Recompute
    // block inputs from predecessor outputs until loops and joins stabilize.
    for _ in 0..(block_count.saturating_mul(8).saturating_add(8)) {
        let mut changed = false;
        for index in 0..block_count {
            if index != 0 {
                let available = predecessors[index]
                    .iter()
                    .filter_map(|pred| outgoing[*pred].as_ref())
                    .collect::<Vec<_>>();
                if !available.is_empty() {
                    let mut merged = HashMap::new();
                    let mut names = std::collections::HashSet::new();
                    for state in &available {
                        names.extend(state.keys().cloned());
                    }
                    for name in names {
                        let first = available[0]
                            .get(&name)
                            .copied()
                            .unwrap_or(StringProvenance::Unknown);
                        let same = available.iter().all(|state| {
                            state
                                .get(&name)
                                .copied()
                                .unwrap_or(StringProvenance::Unknown)
                                == first
                        });
                        merged.insert(
                            name,
                            if same {
                                first
                            } else {
                                StringProvenance::Unknown
                            },
                        );
                    }
                    incoming[index] = Some(merged);
                } else if predecessors[index].is_empty() {
                    incoming[index] = Some(HashMap::new());
                }
            }

            let Some(mut bindings) = incoming[index].clone() else {
                continue;
            };
            for instruction in &function.blocks[index].instructions {
                match &instruction.kind {
                    InstructionKind::String(_) => {
                        if let Some(result) = instruction.result {
                            values.insert(result, StringProvenance::StaticLiteral);
                        }
                    }
                    InstructionKind::Load { name } => {
                        if let Some(result) = instruction.result {
                            values.insert(
                                result,
                                bindings
                                    .get(name)
                                    .copied()
                                    .unwrap_or(StringProvenance::Unknown),
                            );
                        }
                    }
                    InstructionKind::Move { value, source } => {
                        let origin = values
                            .get(value)
                            .copied()
                            .unwrap_or(StringProvenance::Unknown);
                        if let Some(result) = instruction.result {
                            values.insert(
                                result,
                                if origin == StringProvenance::Moved {
                                    StringProvenance::Unknown
                                } else {
                                    origin
                                },
                            );
                        }
                        bindings.insert(source.clone(), StringProvenance::Moved);
                    }
                    InstructionKind::Declare { name, value, .. } => {
                        if let Some(value) = value {
                            let origin = values
                                .get(value)
                                .copied()
                                .unwrap_or(StringProvenance::Unknown);
                            bindings.insert(name.clone(), origin);
                        }
                    }
                    InstructionKind::Store { name, value } => {
                        let origin = values
                            .get(value)
                            .copied()
                            .unwrap_or(StringProvenance::Unknown);
                        bindings.insert(name.clone(), origin);
                    }
                    InstructionKind::Call { name, .. }
                        if string_returning_functions.contains(name.as_str()) =>
                    {
                        if let Some(result) = instruction.result {
                            values.insert(result, StringProvenance::Owned);
                        }
                    }
                    _ => {}
                }
            }
            if outgoing[index].as_ref() != Some(&bindings) {
                outgoing[index] = Some(bindings);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Re-run each reachable block once with stabilized incoming states so
    // every produced ValueId reflects the final CFG solution.
    for (index, block) in function.blocks.iter().enumerate() {
        let Some(mut bindings) = incoming[index].clone() else {
            continue;
        };
        for instruction in &block.instructions {
            match &instruction.kind {
                InstructionKind::String(_) => {
                    if let Some(result) = instruction.result {
                        values.insert(result, StringProvenance::StaticLiteral);
                    }
                }
                InstructionKind::Load { name } => {
                    if let Some(result) = instruction.result {
                        values.insert(
                            result,
                            bindings
                                .get(name)
                                .copied()
                                .unwrap_or(StringProvenance::Unknown),
                        );
                    }
                }
                InstructionKind::Move { value, source } => {
                    let origin = values
                        .get(value)
                        .copied()
                        .unwrap_or(StringProvenance::Unknown);
                    if let Some(result) = instruction.result {
                        values.insert(
                            result,
                            if origin == StringProvenance::Moved {
                                StringProvenance::Unknown
                            } else {
                                origin
                            },
                        );
                    }
                    bindings.insert(source.clone(), StringProvenance::Moved);
                }
                InstructionKind::Declare { name, value, .. } => {
                    if let Some(value) = value {
                        bindings.insert(
                            name.clone(),
                            values
                                .get(value)
                                .copied()
                                .unwrap_or(StringProvenance::Unknown),
                        );
                    }
                }
                InstructionKind::Store { name, value } => {
                    bindings.insert(
                        name.clone(),
                        values
                            .get(value)
                            .copied()
                            .unwrap_or(StringProvenance::Unknown),
                    );
                }
                InstructionKind::Call { name, .. }
                    if string_returning_functions.contains(name.as_str()) =>
                {
                    if let Some(result) = instruction.result {
                        values.insert(result, StringProvenance::Owned);
                    }
                }
                _ => {}
            }
        }
    }

    values
}

#[cfg(test)]
mod tests {
    use super::{analyze_string_provenance, StringProvenance};
    use crate::lexer::Span;
    use crate::mir::{
        BasicBlock, Instruction, InstructionKind, MirFunction, MirModule, MirParameter, MirType,
        Terminator, ValueId,
    };

    fn span() -> Span {
        Span {
            start: 0,
            end: 1,
            line: 1,
            column: 1,
            end_line: 1,
            end_column: 2,
        }
    }

    #[test]
    fn distinguishes_static_literals_from_owned_parameters_and_call_results() {
        let callee = MirFunction {
            name: "make".into(),
            parameters: vec![],
            return_type: MirType::String,
            blocks: vec![BasicBlock {
                id: crate::mir::BlockId(0),
                instructions: vec![],
                terminator: Some(Terminator::Return(None)),
            }],
        };
        let function = MirFunction {
            name: "main".into(),
            parameters: vec![MirParameter {
                name: "input".into(),
                ty: MirType::String,
            }],
            return_type: MirType::Unit,
            blocks: vec![BasicBlock {
                id: crate::mir::BlockId(0),
                instructions: vec![
                    Instruction {
                        result: Some(ValueId(0)),
                        kind: InstructionKind::String("literal".into()),
                        span: span(),
                    },
                    Instruction {
                        result: Some(ValueId(1)),
                        kind: InstructionKind::Load {
                            name: "input".into(),
                        },
                        span: span(),
                    },
                    Instruction {
                        result: Some(ValueId(2)),
                        kind: InstructionKind::Call {
                            name: "make".into(),
                            arguments: vec![],
                        },
                        span: span(),
                    },
                ],
                terminator: Some(Terminator::Return(None)),
            }],
        };
        let module = MirModule {
            functions: vec![callee, function.clone()],
        };
        let origins = analyze_string_provenance(&module, &function);
        assert_eq!(origins[&ValueId(0)], StringProvenance::StaticLiteral);
        assert_eq!(origins[&ValueId(1)], StringProvenance::Owned);
        assert_eq!(origins[&ValueId(2)], StringProvenance::Owned);
    }

    #[test]
    fn does_not_assume_unknown_values_are_heap_owned() {
        let function = MirFunction {
            name: "main".into(),
            parameters: vec![],
            return_type: MirType::Unit,
            blocks: vec![BasicBlock {
                id: crate::mir::BlockId(0),
                instructions: vec![Instruction {
                    result: Some(ValueId(9)),
                    kind: InstructionKind::Load {
                        name: "untracked".into(),
                    },
                    span: span(),
                }],
                terminator: Some(Terminator::Return(None)),
            }],
        };
        let origins = analyze_string_provenance(&MirModule::default(), &function);
        assert_eq!(origins[&ValueId(9)], StringProvenance::Unknown);
    }

    #[test]
    fn branch_join_becomes_unknown_when_ownership_differs_by_path() {
        let function = MirFunction {
            name: "branching".into(),
            parameters: vec![MirParameter {
                name: "text".into(),
                ty: MirType::String,
            }],
            return_type: MirType::Unit,
            blocks: vec![
                BasicBlock {
                    id: crate::mir::BlockId(0),
                    instructions: vec![Instruction {
                        result: Some(ValueId(0)),
                        kind: InstructionKind::Load {
                            name: "text".into(),
                        },
                        span: span(),
                    }],
                    terminator: Some(Terminator::Branch {
                        condition: ValueId(7),
                        then_block: crate::mir::BlockId(1),
                        else_block: crate::mir::BlockId(2),
                    }),
                },
                BasicBlock {
                    id: crate::mir::BlockId(1),
                    instructions: vec![Instruction {
                        result: Some(ValueId(1)),
                        kind: InstructionKind::Move {
                            value: ValueId(0),
                            source: "text".into(),
                        },
                        span: span(),
                    }],
                    terminator: Some(Terminator::Jump(crate::mir::BlockId(3))),
                },
                BasicBlock {
                    id: crate::mir::BlockId(2),
                    instructions: vec![],
                    terminator: Some(Terminator::Jump(crate::mir::BlockId(3))),
                },
                BasicBlock {
                    id: crate::mir::BlockId(3),
                    instructions: vec![Instruction {
                        result: Some(ValueId(2)),
                        kind: InstructionKind::Load {
                            name: "text".into(),
                        },
                        span: span(),
                    }],
                    terminator: Some(Terminator::Return(None)),
                },
            ],
        };
        let origins = analyze_string_provenance(&MirModule::default(), &function);
        assert_eq!(origins[&ValueId(2)], StringProvenance::Unknown);
    }

    #[test]
    fn loop_back_edge_preserves_stable_owned_provenance() {
        let function = MirFunction {
            name: "looping".into(),
            parameters: vec![MirParameter {
                name: "text".into(),
                ty: MirType::String,
            }],
            return_type: MirType::Unit,
            blocks: vec![
                BasicBlock {
                    id: crate::mir::BlockId(0),
                    instructions: vec![],
                    terminator: Some(Terminator::Jump(crate::mir::BlockId(1))),
                },
                BasicBlock {
                    id: crate::mir::BlockId(1),
                    instructions: vec![Instruction {
                        result: Some(ValueId(3)),
                        kind: InstructionKind::Load {
                            name: "text".into(),
                        },
                        span: span(),
                    }],
                    terminator: Some(Terminator::Branch {
                        condition: ValueId(7),
                        then_block: crate::mir::BlockId(1),
                        else_block: crate::mir::BlockId(2),
                    }),
                },
                BasicBlock {
                    id: crate::mir::BlockId(2),
                    instructions: vec![],
                    terminator: Some(Terminator::Return(None)),
                },
            ],
        };
        let origins = analyze_string_provenance(&MirModule::default(), &function);
        assert_eq!(origins[&ValueId(3)], StringProvenance::Owned);
    }

    #[test]
    fn move_marks_the_source_binding_as_transferred() {
        let function = MirFunction {
            name: "main".into(),
            parameters: vec![MirParameter {
                name: "text".into(),
                ty: MirType::String,
            }],
            return_type: MirType::Unit,
            blocks: vec![BasicBlock {
                id: crate::mir::BlockId(0),
                instructions: vec![
                    Instruction {
                        result: Some(ValueId(0)),
                        kind: InstructionKind::Load {
                            name: "text".into(),
                        },
                        span: span(),
                    },
                    Instruction {
                        result: Some(ValueId(1)),
                        kind: InstructionKind::Move {
                            value: ValueId(0),
                            source: "text".into(),
                        },
                        span: span(),
                    },
                    Instruction {
                        result: Some(ValueId(2)),
                        kind: InstructionKind::Load {
                            name: "text".into(),
                        },
                        span: span(),
                    },
                ],
                terminator: Some(Terminator::Return(None)),
            }],
        };
        let origins = analyze_string_provenance(&MirModule::default(), &function);
        assert_eq!(origins[&ValueId(1)], StringProvenance::Owned);
        assert_eq!(origins[&ValueId(2)], StringProvenance::Moved);
    }
}

//! VM `select` Opcode Execution and Deterministic Arbitration

use super::VM;
use crate::value::{ChannelId, Value};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

impl VM {
    /// Advance the select PRNG for one arbitration round.
    fn next_select_seed(&mut self) -> u64 {
        self.select_rng = self.select_rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        Self::mix_select(self.select_rng)
    }

    /// SplitMix64's output function. The arm's channel id, direction, and
    /// ordinal are folded into the round seed before this function is called.
    /// The ordinal breaks ties for duplicate offers without making the later
    /// source arm win deterministically.
    fn mix_select(mut mixed: u64) -> u64 {
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^= mixed >> 31;
        mixed
    }

    /// Score one communication arm for a select arbitration round.
    ///
    /// The ordinal is part of the score deliberately: two arms can name the
    /// same channel and direction. Ambiguous parked offers are deferred until
    /// their owner chooses a value, while endpoint resolution for a completed
    /// operation scores matching duplicate bodies again without changing the
    /// exactly-once channel operation.
    fn select_arm_score(round_seed: u64, index: usize, channel: ChannelId, is_send: bool) -> u64 {
        let kind = u64::from(is_send);
        Self::mix_select(
            round_seed
                ^ channel.wrapping_mul(0xd6e8_feb8_6659_fd93)
                ^ kind.wrapping_mul(0xa5a3_5634_1f12_5d3b)
                ^ (index as u64).wrapping_mul(0x8cb9_2d3b_5e4f_1a77),
        )
    }

    /// Execute a `Select` opcode.
    ///
    /// Encoding (operands follow the opcode byte; `self.ip` is positioned just
    /// past the opcode when this is called):
    /// ```text
    /// Select(0xA5) u8:arm_count  [arm_count × u8:tag]  [arm_count × i16:body_rel]
    /// ```
    /// Tags: 0 = recv, 1 = send, 2 = default. Each `body_rel` is relative to the
    /// byte just after that i16 (same convention as `patch_jump`). The per-arm
    /// operands are pushed onto the stack by codegen *before* the opcode, in arm
    /// order: recv pushes the channel; send pushes channel then value; default
    /// pushes nothing.
    ///
    /// Semantics (Go-like): probe all recv/send arms and choose one ready arm
    /// with the VM's deterministic SplitMix64 arbiter. A recv arm pushes the
    /// received value for the body to bind. If none is ready and a `default`
    /// arm exists, run it (non-blocking poll). Otherwise park the fiber until
    /// any arm becomes ready, then re-run this opcode and re-arbitrate.
    pub(super) fn execute_select(&mut self) -> Result<Option<i32>, String> {
        // The opcode byte was already consumed; remember its offset so a parked
        // select resumes by re-executing this very opcode.
        let select_ip = self.ip - 1;

        let arm_count = self.read_u8()? as usize;

        let mut tags = Vec::with_capacity(arm_count);
        for _ in 0..arm_count {
            tags.push(self.read_u8()?);
        }

        let mut body_targets = Vec::with_capacity(arm_count);
        for _ in 0..arm_count {
            let rel = self.read_i16()?;
            // Target is relative to the byte after this i16 field.
            let target = self.compute_jump_target(rel)?;
            body_targets.push(target);
        }

        // Pop per-arm operands in reverse arm order. Each arm records the channel
        // and (for send) the value, plus whether it is the default.
        enum Arm {
            Recv { channel: ChannelId },
            Send { channel: ChannelId, value: Value },
            Default,
        }

        let mut arms: Vec<Arm> = Vec::with_capacity(arm_count);
        // Build in reverse, then reverse to restore arm order.
        for tag in tags.iter().rev() {
            let arm = match tag {
                0 => {
                    let channel = match self.pop()? {
                        Value::Channel(id) => id,
                        _ => return Err("select recv arm requires a channel".to_string()),
                    };
                    Arm::Recv { channel }
                }
                1 => {
                    let value = self.pop()?;
                    let channel = match self.pop()? {
                        Value::Channel(id) => id,
                        _ => return Err("select send arm requires a channel".to_string()),
                    };
                    Arm::Send { channel, value }
                }
                2 => Arm::Default,
                _ => return Err("invalid select arm tag".to_string()),
            };
            arms.push(arm);
        }
        arms.reverse();

        // If a waker already resolved this select while it was parked, commit to
        // the recorded arm.
        let resolution = self
            .scheduler
            .current_fiber_mut()
            .and_then(|f| f.select_resolution.take());
        if let Some(res) = resolution {
            let round_seed = self.next_select_seed();
            let is_recv = res.recv.is_some();
            let selected = arms
                .iter()
                .enumerate()
                .filter_map(|(index, arm)| match arm {
                    Arm::Recv { channel } if is_recv && *channel == res.channel_id => Some((
                        index,
                        Self::select_arm_score(round_seed, index, *channel, false),
                    )),
                    Arm::Send { channel, .. } if !is_recv && *channel == res.channel_id => Some((
                        index,
                        Self::select_arm_score(round_seed, index, *channel, true),
                    )),
                    _ => None,
                })
                .max_by_key(|(_, score)| *score)
                .map(|(index, _)| index);
            if let Some(index) = selected {
                self.deregister_current_select_waiter();
                if let Some((value, _ok)) = res.recv {
                    self.stack.push(value);
                }
                self.ip = body_targets[index];
                return Ok(None);
            }
            // Resolution did not match any arm (spurious); fall through to a
            // fresh poll below.
        }

        // Probe every communication arm without mutating channel state. The
        // selected index is then committed exactly once, so source order does
        // not privilege receives or earlier arms over other ready choices.
        let ready_indices: Vec<usize> = arms
            .iter()
            .enumerate()
            .filter_map(|(index, arm)| match arm {
                Arm::Recv { channel } => (self.scheduler.select_receive_ready(*channel)
                    && !self.scheduler.select_receive_deferred(*channel))
                .then_some(index),
                Arm::Send { channel, .. } => (self.scheduler.select_send_ready(*channel)
                    && !self.scheduler.select_send_deferred(*channel))
                .then_some(index),
                Arm::Default => None,
            })
            .collect();

        let deferred_communication = arms.iter().any(|arm| match arm {
            Arm::Recv { channel } => self.scheduler.select_receive_deferred(*channel),
            Arm::Send { channel, .. } => self.scheduler.select_send_deferred(*channel),
            Arm::Default => false,
        });

        if !ready_indices.is_empty() {
            let round_seed = self.next_select_seed();
            let arm_idx = ready_indices
                .iter()
                .copied()
                .max_by_key(|index| match &arms[*index] {
                    Arm::Recv { channel } => {
                        Self::select_arm_score(round_seed, *index, *channel, false)
                    }
                    Arm::Send { channel, .. } => {
                        Self::select_arm_score(round_seed, *index, *channel, true)
                    }
                    Arm::Default => unreachable!("default arms are not ready"),
                })
                .expect("ready arm list is non-empty");
            match &arms[arm_idx] {
                Arm::Recv { channel } => {
                    // A cooperative VM cannot mutate this channel between the
                    // probe and commit, so a ready receive must commit. Keep a
                    // defensive fallback for malformed/stale scheduler state.
                    if let Some((value, _ok)) = self.scheduler.try_select_receive(*channel) {
                        self.deregister_current_select_waiter();
                        self.stack.push(value);
                        self.ip = body_targets[arm_idx];
                        return Ok(None);
                    }
                }
                Arm::Send { channel, value } => {
                    if self.scheduler.try_select_send(*channel, value.clone()) {
                        self.deregister_current_select_waiter();
                        self.ip = body_targets[arm_idx];
                        return Ok(None);
                    }
                }
                Arm::Default => unreachable!("default arms are not communication-ready"),
            }
        }

        let recv_ids: Vec<ChannelId> = arms
            .iter()
            .filter_map(|a| match a {
                Arm::Recv { channel } => Some(*channel),
                _ => None,
            })
            .collect();

        // No arm ready. If a default exists, run it (non-blocking poll).
        if !deferred_communication {
            if let Some((i, _)) = arms
                .iter()
                .enumerate()
                .find(|(_, a)| matches!(a, Arm::Default))
            {
                self.deregister_current_select_waiter();
                self.ip = body_targets[i];
                return Ok(None);
            }
        }

        // No default: park until an arm becomes ready, then re-run this opcode.
        if !self.fiber_mode {
            return Err("select requires fiber mode".to_string());
        }

        let send_specs: Vec<(ChannelId, Value)> = arms
            .iter()
            .filter_map(|a| match a {
                Arm::Send { channel, value } => Some((*channel, value.clone())),
                _ => None,
            })
            .collect();

        // Re-push the per-arm operands so that when this fiber wakes and
        // re-executes the Select opcode (ip rewound below), they are on the
        // stack exactly as codegen left them before the opcode.
        for arm in arms.iter() {
            match arm {
                Arm::Recv { channel } => self.stack.push(Value::Channel(*channel)),
                Arm::Send { channel, value } => {
                    self.stack.push(Value::Channel(*channel));
                    self.stack.push(value.clone());
                }
                Arm::Default => {}
            }
        }

        // Resume by re-executing this Select opcode.
        self.ip = select_ip;
        self.save_fiber_state();
        self.scheduler.park_select(&recv_ids, &send_specs);
        if deferred_communication {
            let send_ids: Vec<ChannelId> = send_specs.iter().map(|(id, _)| *id).collect();
            self.scheduler
                .wake_select_counterparts(&recv_ids, &send_ids);
        }
        Ok(None)
    }

    /// De-register the current fiber from every channel it registered on while
    /// parked in a `select`. Called when a woken select-waiter commits to one
    /// arm: the registrations on the *losing* arms must be purged so an
    /// abandoned send value cannot be delivered to a later receiver and an
    /// abandoned recv registration cannot wake (and corrupt) the already
    /// committed/finished fiber. A no-op for a select that never parked.
    fn deregister_current_select_waiter(&mut self) {
        if let Some(current_id) = self.scheduler.current {
            self.scheduler.deregister_select_waiter(current_id);
        }
    }
}

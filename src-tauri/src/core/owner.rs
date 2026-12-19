//! Single-owner Rust session state machine & generation fence for Overfly V3.
//! Keeps desktop UI, safety hooks, inline review bar, and MCP callers synchronized
//! on one authoritative generation-scoped state without React/JS race conditions.

use crate::win::input::release_all_inputs;
use crate::win::overlay;
use crate::win::review_bar;
use crate::win::safety::SafetyController;
use once_cell::sync::OnceCell;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Guiding,
    Acting,
    Reviewing,
    Paused,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub state: SessionState,
    pub generation_id: u64,
    pub observation_id: u64,
    pub scene_revision: u64,
    pub active_review_id: Option<String>,
    pub last_reason: Option<String>,
    pub emergency_stopped: bool,
    pub human_paused: bool,
    pub hooks_installed: bool,
    pub desktop_locked: bool,
}

type StateListener = Arc<dyn Fn(SessionSnapshot) + Send + Sync>;

struct InnerState {
    state: SessionState,
    active_review_id: Option<String>,
    last_reason: Option<String>,
    pre_review_state: SessionState,
}

pub struct ControlOwner {
    generation_id: AtomicU64,
    observation_id: AtomicU64,
    scene_revision: AtomicU64,
    inner: Mutex<InnerState>,
    listener: Mutex<Option<StateListener>>,
}

static GLOBAL_OWNER: OnceCell<Arc<ControlOwner>> = OnceCell::new();

impl ControlOwner {
    fn new_instance() -> Self {
        Self {
            generation_id: AtomicU64::new(1),
            observation_id: AtomicU64::new(0),
            scene_revision: AtomicU64::new(0),
            inner: Mutex::new(InnerState {
                state: SessionState::Idle,
                active_review_id: None,
                last_reason: None,
                pre_review_state: SessionState::Idle,
            }),
            listener: Mutex::new(None),
        }
    }

    pub fn global() -> Arc<Self> {
        GLOBAL_OWNER
            .get_or_init(|| Arc::new(Self::new_instance()))
            .clone()
    }

    pub fn set_listener(&self, listener: StateListener) {
        *self.listener.lock() = Some(listener);
    }

    fn sync_session_active(state: SessionState) {
        let active = matches!(state, SessionState::Guiding | SessionState::Acting);
        SafetyController::global().set_session_active(active);
    }

    fn emit_snapshot(&self) {
        if let Some(cb) = self.listener.lock().clone() {
            cb(self.snapshot());
        }
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        let safety = SafetyController::global().state();
        let guard = self.inner.lock();
        SessionSnapshot {
            state: guard.state,
            generation_id: self.generation_id.load(Ordering::SeqCst),
            observation_id: self.observation_id.load(Ordering::SeqCst),
            scene_revision: self.scene_revision.load(Ordering::SeqCst),
            active_review_id: guard.active_review_id.clone(),
            last_reason: guard.last_reason.clone(),
            emergency_stopped: safety.emergency_stopped,
            human_paused: safety.human_paused,
            hooks_installed: safety.hooks_installed,
            desktop_locked: safety.desktop_locked,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation_id.load(Ordering::SeqCst)
    }

    /// Enforces generation fencing on OS actuation calls: rejects stale in-flight actions
    /// immediately if `Escape`, `HumanTakeover`, or `Stop` bumped the generation.
    pub fn assert_generation(&self, expected: Option<u64>) -> Result<(), crate::win::OverflyError> {
        if let Some(exp) = expected {
            let current = self.generation_id.load(Ordering::SeqCst);
            if current != exp {
                return Err(crate::win::OverflyError::Win32(format!(
                    "Action rejected by stale generation fence ({exp} != {current}) — turn was interrupted"
                )));
            }
        }
        Ok(())
    }

    pub fn bump_observation(&self) -> u64 {
        self.observation_id.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn bump_scene(&self) -> u64 {
        self.scene_revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Starts a new generation-fenced turn (`guide` or `act`) and clears prior safety latches.
    pub fn begin_turn(&self, mode: &str) -> SessionSnapshot {
        let safety = SafetyController::global();
        safety.reset();
        safety.set_reviewing(false);

        let _ = self.generation_id.fetch_add(1, Ordering::SeqCst);
        let new_state = {
            let mut g = self.inner.lock();
            g.state = if mode.eq_ignore_ascii_case("act") {
                SessionState::Acting
            } else {
                SessionState::Guiding
            };
            g.active_review_id = None;
            g.last_reason = None;
            g.state
        };
        Self::sync_session_active(new_state);
        self.emit_snapshot();
        self.snapshot()
    }

    /// Completes a turn ONLY if its `generation_id` is still current (prevents stale overwrites).
    pub fn end_turn(&self, expected_generation: u64) -> SessionSnapshot {
        let current = self.generation_id.load(Ordering::SeqCst);
        if current == expected_generation {
            let safety = SafetyController::global();
            safety.set_turn_active(false);
            safety.set_reviewing(false);
            overlay::clear_cursor_beacon();
            let new_state = {
                let mut g = self.inner.lock();
                if matches!(g.state, SessionState::Guiding | SessionState::Acting | SessionState::Reviewing) {
                    g.state = SessionState::Idle;
                    g.active_review_id = None;
                }
                g.state
            };
            Self::sync_session_active(new_state);
            self.emit_snapshot();
        }
        self.snapshot()
    }

    /// Enters `Reviewing` state: releases held inputs, disarms mouse takeover so the user can
    /// click `Confirm`/`Cancel`, and tracks the active `review_id`.
    pub fn enter_review(&self, review_id: String) -> SessionSnapshot {
        let safety = SafetyController::global();
        safety.set_turn_active(false);
        safety.set_reviewing(true);
        release_all_inputs();
        overlay::clear_cursor_beacon();
        let new_state = {
            let mut g = self.inner.lock();
            g.pre_review_state = g.state;
            g.state = SessionState::Reviewing;
            g.active_review_id = Some(review_id);
            g.state
        };
        Self::sync_session_active(new_state);
        self.emit_snapshot();
        self.snapshot()
    }

    /// Leaves `Reviewing` state if `review_id` matches, restoring the pre-review state.
    pub fn exit_review(&self, review_id: &str) -> SessionSnapshot {
        let safety = SafetyController::global();
        safety.set_reviewing(false);
        let new_state = {
            let mut g = self.inner.lock();
            if g.active_review_id.as_deref() == Some(review_id) {
                g.active_review_id = None;
                if g.state == SessionState::Reviewing {
                    g.state = g.pre_review_state;
                }
            }
            g.state
        };
        Self::sync_session_active(new_state);
        self.emit_snapshot();
        self.snapshot()
    }

    /// Atomic emergency stop / human takeover / user cancel cleanup:
    /// bumps generation & scene fences, cancels any active review bar, releases all held inputs,
    /// clears cursor beacon & overlays, and broadcasts updated session state.
    pub fn interrupt(&self, target_state: SessionState, reason: impl Into<String>) -> SessionSnapshot {
        let reason_str = reason.into();
        let _ = self.generation_id.fetch_add(1, Ordering::SeqCst);
        let _ = self.scene_revision.fetch_add(1, Ordering::SeqCst);

        let safety = SafetyController::global();
        safety.set_turn_active(false);
        safety.set_reviewing(false);
        release_all_inputs();
        crate::win::audio::stop_all();
        review_bar::cancel_active_review(matches!(target_state, SessionState::Stopped));
        overlay::clear_cursor_beacon();
        let _ = overlay::clear_overlay();

        let new_state = {
            let mut g = self.inner.lock();
            g.state = target_state;
            g.active_review_id = None;
            g.last_reason = Some(reason_str);
            g.state
        };
        Self::sync_session_active(new_state);
        self.emit_snapshot();
        self.snapshot()
    }

    pub fn resume(&self) -> SessionSnapshot {
        let safety = SafetyController::global();
        safety.reset();
        safety.set_reviewing(false);
        let new_state = {
            let mut g = self.inner.lock();
            g.state = SessionState::Idle;
            g.active_review_id = None;
            g.last_reason = Some("Resumed by user".into());
            g.state
        };
        Self::sync_session_active(new_state);
        self.emit_snapshot();
        self.snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_generation_fencing_and_interrupt_lifecycle() {
        let _guard = crate::win::safety::SAFETY_TEST_LOCK.blocking_lock();
        let owner = ControlOwner::new_instance();
        let s1 = owner.begin_turn("act");
        assert_eq!(s1.state, SessionState::Acting);
        let g1 = s1.generation_id;

        let s_rev = owner.enter_review("rev-1".into());
        assert_eq!(s_rev.state, SessionState::Reviewing);
        assert_eq!(s_rev.active_review_id.as_deref(), Some("rev-1"));

        let s_stop = owner.interrupt(SessionState::Stopped, "test stop");
        assert_eq!(s_stop.state, SessionState::Stopped);
        assert!(s_stop.generation_id > g1);
        assert!(s_stop.active_review_id.is_none());

        // Stale end_turn from interrupted generation must NOT clobber Stopped state
        let s_stale = owner.end_turn(g1);
        assert_eq!(s_stale.state, SessionState::Stopped);

        // Generation fence must reject stale g1 and accept current generation
        assert!(owner.assert_generation(Some(g1)).is_err());
        assert!(owner.assert_generation(Some(s_stop.generation_id)).is_ok());
        assert!(owner.assert_generation(None).is_ok());

        let s_res = owner.resume();
        assert_eq!(s_res.state, SessionState::Idle);
    }

    #[test]
    fn owner_syncs_safety_session_active_and_tray_pause_reason() {
        let _guard = crate::win::safety::SAFETY_TEST_LOCK.blocking_lock();
        let owner = ControlOwner::new_instance();
        let safety = SafetyController::global();

        let s_act = owner.begin_turn("act");
        assert_eq!(s_act.state, SessionState::Acting);
        assert!(safety.is_session_active());

        // Entering review clears session_active so single Esc cancels only the review bar
        let s_rev = owner.enter_review("rev-sync".into());
        assert_eq!(s_rev.state, SessionState::Reviewing);
        assert!(!safety.is_session_active());

        // Exiting review restores Acting -> session_active becomes true again
        let s_back = owner.exit_review("rev-sync");
        assert_eq!(s_back.state, SessionState::Acting);
        assert!(safety.is_session_active());

        // Completing turn sets Idle -> session_active becomes false
        let s_done = owner.end_turn(s_act.generation_id);
        assert_eq!(s_done.state, SessionState::Idle);
        assert!(!safety.is_session_active());

        // Guiding turn also arms session_active so single Esc stops LLM thinking/overlays
        let s_guide = owner.begin_turn("guide");
        assert_eq!(s_guide.state, SessionState::Guiding);
        assert!(safety.is_session_active());

        // Pausing from tray sets Paused with tray reason (not physical Escape) and clears session_active
        safety.pause_from_tray();
        let s_tray = owner.interrupt(SessionState::Paused, "Paused from system tray");
        assert_eq!(s_tray.state, SessionState::Paused);
        assert_eq!(s_tray.last_reason.as_deref(), Some("Paused from system tray"));
        assert!(s_tray.human_paused);
        assert!(!s_tray.emergency_stopped);
        assert!(!safety.is_session_active());

        let _ = owner.begin_turn("act");
        assert!(safety.is_session_active());
        let s_stop = owner.interrupt(SessionState::Stopped, "Physical Escape pressed");
        assert_eq!(s_stop.state, SessionState::Stopped);
        assert!(!safety.is_session_active());

        let s_res = owner.resume();
        assert_eq!(s_res.state, SessionState::Idle);
        assert!(!safety.is_session_active());
    }
}

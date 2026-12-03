//! Keep the system awake while the native viewer owns a child session.
//!
//! `SetThreadExecutionState` is per-thread, so this guard must be created on
//! the UI thread and dropped there. It asks the system not to sleep; it does
//! not force the display on.

use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED, EXECUTION_STATE,
};

pub struct KeepAwake {
    active: bool,
}

impl KeepAwake {
    pub fn acquire() -> Self {
        let flags = EXECUTION_STATE(ES_CONTINUOUS.0 | ES_SYSTEM_REQUIRED.0);
        let previous = unsafe { SetThreadExecutionState(flags) };
        Self {
            active: previous.0 != 0,
        }
    }

    pub fn active(&self) -> bool {
        self.active
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
    }
}

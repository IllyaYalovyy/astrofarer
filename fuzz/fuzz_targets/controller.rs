#![no_main]

use astrofarer_core::controller::{Controller, ControllerState};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|actions: &[u8]| {
    let controller = Controller::default();
    let mut terminal = None;
    for action in actions {
        match action % 4 {
            0 => controller.pause(),
            1 => controller.unpause(),
            2 => {
                controller.cancel();
                terminal.get_or_insert(ControllerState::Cancelled);
            }
            _ => {
                controller.set_state(ControllerState::Failed);
                terminal.get_or_insert(ControllerState::Failed);
            }
        }
        if let Some(expected) = terminal {
            assert_eq!(controller.state(), expected);
        } else {
            assert_eq!(controller.is_paused(), action % 4 == 0);
        }
    }
});

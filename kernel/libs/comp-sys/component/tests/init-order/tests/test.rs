// SPDX-License-Identifier: MPL-2.0

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use component::{ComponentRegistry, InitStage, init_component};

static MANUAL_INIT: AtomicBool = AtomicBool::new(false);

#[init_component]
fn kernel_init() -> Result<(), component::ComponentInitError> {
    assert!(first_init::HAS_INIT.load(Relaxed));
    assert!(second_init::HAS_INIT.load(Relaxed));
    Ok(())
}

fn manual_init() -> Result<(), component::ComponentInitError> {
    MANUAL_INIT.store(true, Relaxed);
    Ok(())
}

component::submit!(ComponentRegistry::new(
    InitStage::Process,
    &manual_init,
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/test.rs"),
));

#[test]
fn initializes_dependencies_before_dependents_and_only_the_requested_stage() {
    component::init_all(InitStage::Bootstrap, component::parse_metadata!()).unwrap();
    assert!(first_init::HAS_INIT.load(Relaxed));
    assert!(second_init::HAS_INIT.load(Relaxed));
    assert!(!MANUAL_INIT.load(Relaxed));
    component::init_all(InitStage::Process, component::parse_metadata!()).unwrap();
    assert!(MANUAL_INIT.load(Relaxed));
}

// SPDX-License-Identifier: MPL-2.0

use std::sync::atomic::Ordering::Relaxed;

use component::InitStage;
use foo::{INIT_BOOTSTRAP, INIT_KTHREAD, INIT_PROCESS};

fn main() {
    component::init_all(component::InitStage::Bootstrap, component::parse_metadata!()).unwrap();
    assert_eq!(INIT_BOOTSTRAP.load(Relaxed), true);
    component::init_all(component::InitStage::Kthread, component::parse_metadata!()).unwrap();
    assert_eq!(INIT_KTHREAD.load(Relaxed), true);
    component::init_all(component::InitStage::Process, component::parse_metadata!()).unwrap();
    assert_eq!(INIT_PROCESS.load(Relaxed), true);
}

// SPDX-License-Identifier: MPL-2.0

use std::{fs, path::Path};

use regex::Regex;

use super::{build::do_cached_build, util::DEFAULT_TARGET_RELPATH};
use crate::{
    base_crate::{BaseCrateType, new_base_crate},
    bundle::{QemuExit, classify_qemu_exit_status},
    cli::TestArgs,
    config::{Config, scheme::ActionChoice},
    error::Errno,
    error_msg,
    util::{DirGuard, get_current_crates, get_target_directory},
};

pub fn execute_test_command(config: &Config, args: &TestArgs) {
    let crates = get_current_crates();
    let mut exit_code = 0;
    let mut total = TestCounts::default();
    let mut crates_without_tests = Vec::new();

    for crate_info in crates {
        std::env::set_current_dir(&crate_info.path).unwrap();
        let qemu_exit = test_current_crate(config, args);
        exit_code = exit_code.max(match qemu_exit {
            QemuExit::Success => 0,
            QemuExit::Failed => 1,
            QemuExit::Unknown => 2,
        });

        let Some(results_log) = &args.results_log else {
            continue;
        };
        match read_test_counts(&config.work_dir.join(results_log)) {
            Some(counts) => {
                if counts == TestCounts::default() {
                    crates_without_tests.push(crate_info.name);
                }
                total.add(counts);
            }
            None => {
                error_msg!(
                    "No test runner output for crate `{}` in {:?}",
                    crate_info.name,
                    results_log
                );
                exit_code = exit_code.max(2);
            }
        }
    }

    if args.results_log.is_some() {
        println!(
            "[OSDK] test totals: {} passed; {} failed; {} filtered out",
            total.passed, total.failed, total.filtered_out
        );
        println!(
            "[OSDK] crates without tests: {}",
            crates_without_tests.join(", ")
        );
        if total.passed + total.failed == 0 {
            error_msg!("No test ran");
            exit_code = exit_code.max(1);
        }
    }

    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct TestCounts {
    passed: usize,
    failed: usize,
    filtered_out: usize,
}

impl TestCounts {
    fn add(&mut self, other: Self) {
        self.passed += other.passed;
        self.failed += other.failed;
        self.filtered_out += other.filtered_out;
    }
}

fn read_test_counts(log_path: &Path) -> Option<TestCounts> {
    let log = fs::read(log_path).ok()?;
    parse_test_counts(&String::from_utf8_lossy(&log))
}

/// Sums the result lines that `osdk-test-kernel` printed.
///
/// Returns `None` if the log does not show that the test runner started.
fn parse_test_counts(log: &str) -> Option<TestCounts> {
    if !log.contains("[ktest runner] running ") {
        return None;
    }

    let result_line =
        Regex::new(r"test result: .* (\d+) passed; (\d+) failed; (\d+) filtered out").unwrap();
    let mut total = TestCounts::default();
    for captures in result_line.captures_iter(log) {
        let count = |index: usize| captures[index].parse::<usize>().unwrap();
        total.add(TestCounts {
            passed: count(1),
            failed: count(2),
            filtered_out: count(3),
        });
    }
    Some(total)
}

pub fn test_current_crate(config: &Config, args: &TestArgs) -> QemuExit {
    let current_crates = get_current_crates();
    if current_crates.len() != 1 {
        error_msg!("The current directory contains more than one crate");
        std::process::exit(Errno::TooManyCrates as _);
    }
    let current_crate = get_current_crates().remove(0);

    let cargo_target_directory = get_target_directory();
    let osdk_output_directory = cargo_target_directory.join(DEFAULT_TARGET_RELPATH);

    // A special case is that we use OSDK to test the OSDK test runner crate
    // itself. We check it by name.
    let runner_self_test = if current_crate.name == "osdk-test-kernel" {
        if matches!(option_env!("OSDK_LOCAL_DEV"), Some("1")) {
            true
        } else {
            error_msg!("The tested crate name collides with the OSDK test runner crate");
            std::process::exit(Errno::BadCrateName as _);
        }
    } else {
        false
    };

    let target_crate_dir = new_base_crate(
        BaseCrateType::Test,
        osdk_output_directory.join(&current_crate.name),
        &current_crate.name,
        &current_crate.path,
        !runner_self_test,
    );

    let main_rs_path = target_crate_dir.join("src").join("main.rs");

    let ktest_test_whitelist = match &args.test_name {
        Some(name) => format!(r#"Some(&["{}"])"#, name),
        None => r#"None"#.to_string(),
    };

    let mut ktest_crate_whitelist = vec![current_crate.name.clone()];
    if let Some(name) = &args.test_name {
        ktest_crate_whitelist.push(name.clone());
    }

    // Append the ktest static variable and the runner reference to the
    // `main.rs` file.
    let ktest_main_rs = format!(
        r#"

{}

// SAFETY: The name does not collide with other symbols.
#[unsafe(no_mangle)]
pub static KTEST_TEST_WHITELIST: Option<&[&str]> = {};
// SAFETY: The name does not collide with other symbols.
#[unsafe(no_mangle)]
pub static KTEST_CRATE_WHITELIST: Option<&[&str]> = Some(&{:#?});

"#,
        if runner_self_test {
            ""
        } else {
            "extern crate osdk_test_kernel;"
        },
        ktest_test_whitelist,
        ktest_crate_whitelist,
    );
    let mut main_rs_content = fs::read_to_string(&main_rs_path).unwrap();
    main_rs_content.push_str(&ktest_main_rs);
    fs::write(&main_rs_path, main_rs_content).unwrap();

    // Build the kernel with the given base crate
    let default_bundle_directory = osdk_output_directory.join(&current_crate.name);
    let dir_guard = DirGuard::change_dir(&target_crate_dir);
    let bundle = do_cached_build(
        default_bundle_directory,
        &osdk_output_directory,
        &cargo_target_directory,
        config,
        ActionChoice::Test,
        &["--cfg ktest", "-C panic=unwind"],
    );
    drop(dir_guard);

    let exit_status = bundle.run_qemu_and_wait(config, ActionChoice::Test);
    classify_qemu_exit_status(exit_status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_colored_result_lines() {
        let log = "\n[ktest runner] running 7 tests in 2 crates\r\n\
            \r\ntest result: \u{1b}[31mFAILED\u{1b}[39m. 4 passed; 1 failed; 2 filtered out.\r\n";
        assert_eq!(
            parse_test_counts(log),
            Some(TestCounts {
                passed: 4,
                failed: 1,
                filtered_out: 2,
            })
        );
    }

    #[test]
    fn distinguishes_no_tests_from_no_runner() {
        let log = "[ktest runner] running 3 tests in 1 crates\n\
            [ktest runner] skipping crate \"ostd\".\n[ktest runner] All crates tested.\n";
        assert_eq!(parse_test_counts(log), Some(TestCounts::default()));
        assert_eq!(parse_test_counts("BdsDxe: failed to load Boot0001\n"), None);
    }
}

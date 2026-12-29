//! (review) `strand_core::limits`, each case in a process of its own: this
//! test runs itself again.

use std::process::{Command, Output};
use std::time::{Duration, Instant};

use strand_core::limits::{hold_to, working};

fn again(case: &str) -> Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_child", "--nocapture", "--test-threads=1"])
        .env("STRAND_LIMITS_CASE", case)
        .output()
        .unwrap()
}

/// Uses `cpu` of processor time.
fn spin(cpu: Duration) {
    let at = Instant::now();
    while at.elapsed() < cpu {
        std::hint::spin_loop();
    }
}

/// Not a case of its own: what [`again`] runs.
#[test]
fn a_child() {
    let Ok(case) = std::env::var("STRAND_LIMITS_CASE") else {
        return;
    };
    hold_to("the command", 512 << 20, Duration::from_secs(1));
    match case.as_str() {
        "endless" => {
            let _work = working();
            spin(Duration::from_secs(60));
        }
        "many" => {
            for _ in 0..4 {
                let _work = working();
                spin(Duration::from_millis(500));
            }
            spin(Duration::from_secs(2));
        }
        "memory" => {
            let mut held = Vec::new();
            for _ in 0..64 {
                held.push(vec![1u8; 64 << 20]);
            }
            println!("held {}", held.len());
        }
        _ => unreachable!(),
    }
    println!("ended by itself");
}

#[test]
fn work_without_an_end_ends_the_command() {
    let at = Instant::now();
    let out = again("endless");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("the command: stopped after 1 s"), "{said}");
    assert!(at.elapsed() < Duration::from_secs(40), "{:?}", at.elapsed());
}

/// The limit is one piece of work's, and nothing's between two.
#[test]
fn much_work_in_pieces_goes_on() {
    let out = again("many");
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("ended by itself"));
}

#[test]
fn memory_without_an_end_ends_the_command() {
    let out = again("memory");
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(said.contains("memory allocation of"), "{said}");
}

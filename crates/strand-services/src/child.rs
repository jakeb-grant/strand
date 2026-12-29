//! What every program the shell starts gets back between `fork` and
//! `exec`: the process-wide settings strand changed for itself only; and
//! the environment it gets ([`child_env`]): strand's own, less what
//! addresses this shell only.
//!
//! `strand` turns transparent huge pages off for its own process from an
//! ELF constructor ([`thp_off`], the memory budget: decisions.md
//! wave4-exitMemory), except for regions it advises (its largest pixel
//! buffers, on kernels with `PR_THP_DISABLE_EXCEPT_ADVISED`: decisions.md
//! m5-speed-thp). The kernel keeps that flag across `fork` and `execve`,
//! so without [`restore_in_child`] every app the launcher starts, every
//! `from exec` service and the editor the overlay opens, and their
//! children, would run without THP for life.
//!
//! Signals survive `exec` the same way: strand blocks SIGINT and SIGTERM
//! on every thread for its signalfd, std's `Command` keeps the mask on
//! purpose, and an ignored signal stays ignored. So [`restore_in_child`]
//! also clears the mask and resets every disposition: a program must be
//! able to hear `rec.stop()`, a terminal's Ctrl-C and its death signal
//! (bead #17; decisions.md child-signals).
//!
//! (public-release review) From the first password field it shows, strand
//! leaves no core dump ([`core_off`]: the soft `RLIMIT_CORE` at 0), since
//! a dump would hold what was typed. A limit is inherited too, so
//! [`restore_in_child`] gives a program the one strand itself inherited.
//!
//! (review) The run may hold many more open files than it starts with
//! ([`more_files`]); a program it starts gets the old limit back, as one that
//! uses `select` fails on a file past 1024.
//!
//! Variables strand sets for its own process before `main`
//! ([`set_own_var`]: the Vulkan loader's driver filter, decisions.md
//! gpu-first) are given back as strand inherited them the same way.

use std::ffi::{OsStr, OsString};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

/// Variables strand set for its own process ([`set_own_var`]), each with
/// the value it inherited.
static OWN_VARS: Mutex<Vec<(&'static str, Option<OsString>)>> = Mutex::new(Vec::new());

/// Sets `var` to `value` for strand's own process only, remembering what
/// it inherited: [`child_env`] gives every program strand starts that
/// back (gpu-first review: the Vulkan loader's driver filter, which an
/// app the launcher starts must not inherit).
///
/// # Safety
///
/// It changes the process environment: call it only while no other
/// thread runs (an ELF constructor before `main`, as `process_setup!`
/// does).
pub unsafe fn set_own_var(var: &'static str, value: &OsStr) {
    let was = std::env::var_os(var);
    // SAFETY: no other thread runs (the caller's contract).
    unsafe { std::env::set_var(var, value) };
    OWN_VARS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((var, was));
}

/// Gives `cmd` back the values `own` records as inherited.
fn give_back(cmd: &mut std::process::Command, own: &[(&'static str, Option<OsString>)]) {
    for (var, was) in own {
        match was {
            Some(v) => cmd.env(var, v),
            None => cmd.env_remove(var),
        };
    }
}

/// The soft `RLIMIT_CORE` strand inherited, once [`core_off`] has run;
/// [`AS_INHERITED`] before (no limit a kernel gives: `RLIM_INFINITY` is one
/// more).
static CORE_SOFT: AtomicU64 = AtomicU64::new(AS_INHERITED);
const AS_INHERITED: u64 = u64::MAX - 1;

/// The same of `RLIMIT_NOFILE`, once [`more_files`] has run.
static FILES_SOFT: AtomicU64 = AtomicU64::new(AS_INHERITED);

/// (review) Lets this process hold as many open files as it is allowed. A
/// session starts programs with 1024 and allows far more. Other programs'
/// messages bring open files (a D-Bus call can carry hundreds, each ask for
/// what was copied carries one), and one that comes when no more may be held
/// is dropped by the kernel: from the compositor, that ends the connection,
/// and the shell with it. The kernel also refuses to send one while the
/// user's programs have more than this limit on their way. For the run, once;
/// a failure leaves the limit.
pub fn more_files() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `getrlimit` writes one `rlimit`.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
            return;
        }
        let was = lim.rlim_cur;
        lim.rlim_cur = lim.rlim_max;
        // SAFETY: `setrlimit` reads one `rlimit`.
        if lim.rlim_cur > was && unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) } == 0 {
            FILES_SOFT.store(was, Ordering::Relaxed);
        }
    });
}

/// (public-release review) Turns core dumps off for strand's own process
/// (the soft `RLIMIT_CORE` at 0, the hard one left, so a program it
/// starts can have the old one back). The run calls it when a password
/// field is first shown or a lock first asked for: a password typed
/// into a config's `input` is text in this process's memory as any other
/// while it is on screen, and the last few stay to redact logs and
/// reports, so a dump written to disk after a crash would hold them. A
/// crash before that still dumps. Where `core_pattern` pipes dumps to a
/// program, that program decides: systemd-coredump keeps none for a
/// limit of 0. Once per process; a failure is ignored (the limit stays).
pub fn core_off() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `getrlimit` writes one `rlimit`.
        if unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut lim) } != 0 {
            return;
        }
        CORE_SOFT.store(lim.rlim_cur, Ordering::Relaxed);
        lim.rlim_cur = 0;
        // SAFETY: `setrlimit` reads one `rlimit`.
        unsafe { libc::setrlimit(libc::RLIMIT_CORE, &lim) };
    });
}

/// `PR_SET_THP_DISABLE`'s flag (Linux 6.18) that keeps THP for regions
/// advised `MADV_HUGEPAGE` (not in `libc` yet).
const PR_THP_DISABLE_EXCEPT_ADVISED: libc::c_ulong = 1 << 1;

/// What `PR_GET_THP_DISABLE` said before [`thp_off`] (inherited from
/// strand's own parent): 0 THP on, 1 off, 3 off except advised regions;
/// [`UNKNOWN`] when [`thp_off`] never ran.
static INHERITED: AtomicU8 = AtomicU8::new(UNKNOWN);
const UNKNOWN: u8 = u8::MAX;

/// Whether [`thp_off`] left THP on for advised regions (the kernel has
/// `PR_THP_DISABLE_EXCEPT_ADVISED`).
static EXCEPT_ADVISED: AtomicU8 = AtomicU8::new(0);

/// Turn transparent huge pages off for this process but for regions it
/// advises `MADV_HUGEPAGE` (all of them on a kernel older than 6.18),
/// remembering what it inherited so children get that back. Makes at
/// most three `prctl` calls and does not allocate: safe from an ELF
/// constructor before `main`. A failure (an old kernel) leaves the
/// default.
pub fn thp_off() {
    // SAFETY: `prctl` with integer arguments only.
    let was = unsafe { libc::prctl(libc::PR_GET_THP_DISABLE, 0, 0, 0, 0) };
    if was < 0 {
        return;
    }
    // SAFETY: as above.
    let advised = unsafe {
        libc::prctl(
            libc::PR_SET_THP_DISABLE,
            1 as libc::c_ulong,
            PR_THP_DISABLE_EXCEPT_ADVISED,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        )
    } == 0;
    // SAFETY: as above.
    if advised || unsafe { libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0) } == 0 {
        EXCEPT_ADVISED.store(u8::from(advised), Ordering::Relaxed);
        // The first call's view is the inherited one; a later call sees
        // strand's own setting.
        let _ = INHERITED.compare_exchange(
            UNKNOWN,
            (was as u8) & 3,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
}

/// Whether THP stays on for the regions strand advises (the kernel took
/// `PR_THP_DISABLE_EXCEPT_ADVISED`); false before [`thp_off`] ran.
pub fn thp_on_for_advised() -> bool {
    EXCEPT_ADVISED.load(Ordering::Relaxed) != 0
}

/// One past the highest signal number on Linux (`_NSIG` is 65 on every
/// architecture but MIPS, where the extra numbers are refused and ignored).
const SIGNALS_END: libc::c_int = 65;

/// In a child between `fork` and `exec`: every signal to its default and
/// nothing blocked. A signal a handler caught is reset by `exec` itself;
/// this is for what is not, an ignored signal and the mask. Only
/// async-signal-safe calls. SIGKILL, SIGSTOP and the signals libc keeps
/// for itself refuse the change, which is ignored.
fn clean_signals() {
    // SAFETY: `signal` with `SIG_DFL` and `sigemptyset`/`pthread_sigmask`
    // on a local set are async-signal-safe and change only this process.
    unsafe {
        for sig in 1..SIGNALS_END {
            libc::signal(sig, libc::SIG_DFL);
        }
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::pthread_sigmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
    }
}

/// In a child between `fork` and `exec` (`CommandExt::pre_exec`): clear
/// the signal mask and every signal's disposition ([`clean_signals`]),
/// and give it back the transparent huge page setting strand itself
/// inherited (a no-op when [`thp_off`] never ran). Only async-signal-safe
/// calls (`signal`, `pthread_sigmask`, an atomic load, `prctl`, and the
/// `getrlimit` and `setrlimit` system calls). A failure is ignored: the
/// program still runs. (public-release review) It also gets back the
/// core dump limit strand inherited, once [`core_off`] has lowered
/// strand's own, and its limit on open files, once [`more_files`] has raised
/// it.
pub fn restore_in_child() {
    clean_signals();
    for (soft, limit) in [
        (&CORE_SOFT, libc::RLIMIT_CORE),
        (&FILES_SOFT, libc::RLIMIT_NOFILE),
    ] {
        let soft = soft.load(Ordering::Relaxed);
        if soft == AS_INHERITED {
            continue;
        }
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: each call reads or writes one `rlimit`.
        unsafe {
            if libc::getrlimit(limit, &mut lim) == 0 {
                lim.rlim_cur = soft.min(lim.rlim_max);
                libc::setrlimit(limit, &lim);
            }
        }
    }
    let inherited = INHERITED.load(Ordering::Relaxed);
    if inherited != UNKNOWN {
        let off = libc::c_ulong::from(inherited & 1);
        let flags = libc::c_ulong::from(inherited) & PR_THP_DISABLE_EXCEPT_ADVISED;
        // SAFETY: `prctl` with integer arguments only.
        unsafe {
            libc::prctl(
                libc::PR_SET_THP_DISABLE,
                off,
                flags,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            )
        };
    }
}

/// (M5) The variables a launched program reads its xdg-activation token
/// from: the protocol's, and the startup-notification one older toolkits
/// read (the same token, as the xdg-activation spec asks).
pub const ACTIVATION_VARS: [&str; 2] = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"];

/// The variables that address one running shell, not the session: the
/// socket it answers on (`STRAND_SOCKET`), the directory it keeps its
/// state in (`STRAND_STATE_DIR`), and (services-round) greetd's socket
/// when it is the greeter (`GREETD_SOCK`: only its `greetd` store logs
/// in, never a program it starts). A program strand starts never inherits
/// them, so a terminal opened from a second instance reaches the
/// display's shell with `strand set`, as one opened anywhere else does,
/// and keeps nothing in that instance's state (spec section 13;
/// decisions.md launch-env).
pub const INSTANCE_VARS: [&str; 3] = [
    "STRAND_SOCKET",
    strand_core::persist::STATE_DIR_VAR,
    crate::greetd::SOCKET_VAR,
];

/// The environment of a program strand starts: strand's own, with the
/// activation variables ([`ACTIVATION_VARS`]) set to `token`, the token
/// for the press that launched it, or removed with none (a program never
/// inherits the token strand itself was started with: spent, and meant
/// for strand's own window), [`INSTANCE_VARS`] removed, and the variables
/// strand set for itself ([`set_own_var`]) as it inherited them. Every
/// program strand starts goes through it, beside [`restore_in_child`]:
/// an app launch, a declared action's command, an `exec` source, a
/// `file` element's `run:` and the overlay's editor. It is done on the
/// `Command` before `fork` (setting the environment between `fork` and
/// `exec` is not async-signal-safe).
pub fn child_env(cmd: &mut std::process::Command, token: Option<&str>) {
    for var in ACTIVATION_VARS {
        match token {
            Some(t) => cmd.env(var, t),
            None => cmd.env_remove(var),
        };
    }
    for var in INSTANCE_VARS {
        cmd.env_remove(var);
    }
    give_back(cmd, &OWN_VARS.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Whether THP is on for `status` (a `/proc/<pid>/status` text): the
/// `THP_enabled:` line, `None` on kernels without it (tests).
pub fn thp_enabled(status: &str) -> Option<bool> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("THP_enabled:"))
        .map(|v| v.trim() == "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A launch with a token carries it in both variables; one without
    /// carries neither, even one strand inherited (an explicit removal
    /// overrides the inherited environment); neither carries the
    /// variables that address this shell.
    #[test]
    fn a_launch_carries_its_token_and_never_an_inherited_one() {
        let envs = |cmd: &std::process::Command| -> Vec<(String, Option<String>)> {
            cmd.get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|v| v.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        };
        let mut cmd = std::process::Command::new("true");
        child_env(&mut cmd, Some("tok"));
        let mut got = envs(&cmd);
        got.sort();
        assert_eq!(
            got,
            [
                ("DESKTOP_STARTUP_ID".into(), Some("tok".into())),
                ("GREETD_SOCK".into(), None),
                ("STRAND_SOCKET".into(), None),
                ("STRAND_STATE_DIR".into(), None),
                ("XDG_ACTIVATION_TOKEN".into(), Some("tok".into())),
            ]
        );
        let mut cmd = std::process::Command::new("true");
        cmd.env("XDG_ACTIVATION_TOKEN", "stale");
        cmd.env("STRAND_SOCKET", "/run/user/1000/strand-launcher.sock");
        child_env(&mut cmd, None);
        let mut got = envs(&cmd);
        got.sort();
        assert_eq!(
            got,
            [
                ("DESKTOP_STARTUP_ID".into(), None),
                ("GREETD_SOCK".into(), None),
                ("STRAND_SOCKET".into(), None),
                ("STRAND_STATE_DIR".into(), None),
                ("XDG_ACTIVATION_TOKEN".into(), None),
            ]
        );
    }

    /// Signals 32 and 33, which libc keeps for itself and refuses to touch
    /// (a process manager above the test may leave 32 ignored).
    const LIBC_OWN: u64 = 0b11 << 31;

    /// The signal lines of a program's `/proc/self/status`, as hex words.
    fn signal_lines(status: &str) -> Vec<(String, u64)> {
        status
            .lines()
            .filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                ["SigBlk", "SigIgn"].contains(&k).then(|| {
                    let held = u64::from_str_radix(v.trim(), 16).expect("a hex mask");
                    (k.to_string(), held & !LIBC_OWN)
                })
            })
            .collect()
    }

    /// (bead #17) A program starts with nothing blocked and nothing
    /// ignored, whatever the process that starts it holds: `signal_fd`'s
    /// mask, and any disposition strand itself was started with (`nohup`
    /// ignores SIGHUP, a shell's `&` SIGINT). Both survive `exec`, and
    /// std's `Command` keeps the mask on purpose. The child sets them up
    /// itself here so the test process keeps its own.
    #[test]
    fn a_program_starts_with_a_clean_signal_mask_and_default_dispositions() {
        use std::os::unix::process::CommandExt as _;
        let held = |clean: bool| {
            let mut cmd = std::process::Command::new("cat");
            cmd.arg("/proc/self/status");
            // SAFETY: only async-signal-safe calls, as `pre_exec` requires.
            unsafe {
                cmd.pre_exec(move || {
                    let mut set: libc::sigset_t = std::mem::zeroed();
                    libc::sigemptyset(&mut set);
                    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGUSR1] {
                        libc::sigaddset(&mut set, sig);
                    }
                    libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
                    for sig in [libc::SIGINT, libc::SIGHUP, libc::SIGUSR2] {
                        libc::signal(sig, libc::SIG_IGN);
                    }
                    if clean {
                        restore_in_child();
                    }
                    Ok(())
                });
            }
            let out = cmd.output().expect("cat runs");
            signal_lines(&String::from_utf8_lossy(&out.stdout))
        };
        let bit = |sig: i32| 1u64 << (sig - 1);
        // The set-up does hold them when nothing cleans them.
        let dirty = held(false);
        assert_eq!(
            dirty,
            [
                (
                    "SigBlk".to_string(),
                    bit(libc::SIGINT) | bit(libc::SIGTERM) | bit(libc::SIGUSR1)
                ),
                (
                    "SigIgn".to_string(),
                    bit(libc::SIGINT) | bit(libc::SIGHUP) | bit(libc::SIGUSR2)
                ),
            ]
        );
        assert_eq!(
            held(true),
            [("SigBlk".to_string(), 0), ("SigIgn".to_string(), 0)]
        );
    }

    /// (public-release review) Once a password field has been shown,
    /// strand's own soft core limit is 0 and a program it starts has the
    /// limit strand inherited. The test process's own limit is lowered
    /// to a size of its own first, so the two can be told apart, and is
    /// left at 0 (no test here wants a dump).
    #[test]
    fn a_program_gets_the_core_limit_strand_inherited() {
        use std::os::unix::process::CommandExt as _;
        let soft = |limits: &str| {
            limits
                .lines()
                .find_map(|l| l.strip_prefix("Max core file size"))
                .and_then(|l| l.split_whitespace().next().map(str::to_string))
                .expect("a core limit line")
        };
        let own = || soft(&std::fs::read_to_string("/proc/self/limits").expect("limits"));
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: each call reads or writes one `rlimit`.
        let inherited = unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_CORE, &mut lim), 0);
            if lim.rlim_max >= 8192 {
                lim.rlim_cur = 8192;
                assert_eq!(libc::setrlimit(libc::RLIMIT_CORE, &lim), 0);
            }
            own()
        };
        core_off();
        core_off();
        assert_eq!(own(), "0");
        let mut cmd = std::process::Command::new("cat");
        cmd.arg("/proc/self/limits");
        // SAFETY: only async-signal-safe calls, as `pre_exec` requires.
        unsafe {
            cmd.pre_exec(|| {
                restore_in_child();
                Ok(())
            });
        }
        let out = cmd.output().expect("cat runs");
        assert_eq!(soft(&String::from_utf8_lossy(&out.stdout)), inherited);
        assert_eq!(own(), "0", "strand's own stays off");
    }

    /// (review) The run may hold many open files; a program it starts gets
    /// the limit strand inherited. In a process of its own (this test runs
    /// itself again): the others here share one limit.
    #[test]
    fn a_program_gets_the_file_limit_strand_inherited() {
        use std::os::unix::process::CommandExt as _;
        let soft = |limits: &str| -> u64 {
            limits
                .lines()
                .find_map(|l| l.strip_prefix("Max open files"))
                .and_then(|l| l.split_whitespace().next()?.parse().ok())
                .expect("an open files line")
        };
        if std::env::var_os("STRAND_FILES_CASE").is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "child::tests::a_program_gets_the_file_limit_strand_inherited",
                ])
                .env("STRAND_FILES_CASE", "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
            return;
        }
        let mut lim = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: each call reads or writes one `rlimit`.
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim), 0);
            lim.rlim_cur = 200;
            assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &lim), 0);
        }
        more_files();
        let own = std::fs::read_to_string("/proc/self/limits").unwrap();
        assert_eq!(soft(&own), lim.rlim_max);
        let mut cmd = std::process::Command::new("cat");
        cmd.arg("/proc/self/limits");
        // SAFETY: only async-signal-safe calls, as `pre_exec` requires.
        unsafe {
            cmd.pre_exec(|| {
                restore_in_child();
                Ok(())
            });
        }
        let out = cmd.output().expect("cat runs");
        assert_eq!(soft(&String::from_utf8_lossy(&out.stdout)), 200);
    }

    /// The lines of `source`'s `Command::new`s with no [`restore_in_child`]
    /// call before the next one (or the end): comments do not count. Text,
    /// not a parse: it holds the usual shape, a `Command` made, then set up
    /// and spawned, and a call in the wrong function would still pass.
    fn unrestored_spawns(source: &str, call: &str) -> Vec<usize> {
        let mut found = Vec::new();
        let mut open: Option<usize> = None;
        for (i, line) in source.lines().enumerate() {
            let code = line.split("//").next().unwrap_or_default();
            if code.contains(call) {
                open = None;
            }
            if code.contains("Command::new(") {
                found.extend(open.replace(i + 1));
            }
        }
        found.extend(open);
        found
    }

    /// The check counts spawns, not files.
    #[test]
    fn a_second_spawn_in_a_file_needs_its_own_restore() {
        let call = "restore_in_child()";
        let one = "let c = Command::new(a);\nrestore_in_child();\n";
        assert_eq!(unrestored_spawns(one, call), Vec::<usize>::new());
        let two = format!("{one}let d = Command::new(b);\nd.spawn();\n");
        assert_eq!(unrestored_spawns(&two, call), [3]);
        let first = format!("let d = Command::new(b);\n{one}");
        assert_eq!(unrestored_spawns(&first, call), [1]);
        let comment = "let d = Command::new(b);\n// restore_in_child()\n";
        assert_eq!(unrestored_spawns(comment, call), [1]);
    }

    /// Every program the shell starts goes through [`restore_in_child`]:
    /// each `Command::new` in the shell's own code is followed by a call.
    /// `strand-auth` is a library without `strand-services`: its spawn runs
    /// the `pre_exec` hook it is given, and each `Client::new` in the shell
    /// must give it [`restore_in_child`].
    #[test]
    fn every_spawn_site_restores_the_child() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        // Code that starts nothing of a shell's: test support and benches.
        let not_the_shell = [
            "strand-services/src/testing.rs",
            "strand/src/bench.rs",
            "strand/src/run/tests.rs",
        ];
        // Tools beside the shell: they start programs from a terminal and
        // hold no signal state of their own to pass on.
        let not_a_shell_crate = ["strand-site", "strand-dev", "strand-test-support"];
        let mut files = Vec::new();
        let mut dirs = vec![crates.clone()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).expect("the crates are read") {
                let p = e.expect("an entry").path();
                if p.is_dir() {
                    if p.file_name().is_some_and(|n| n != "tests" && n != "target") {
                        dirs.push(p);
                    }
                } else if p.extension().is_some_and(|x| x == "rs")
                    && p.file_name().is_some_and(|n| n != "build.rs")
                {
                    files.push(p);
                }
            }
        }
        let mut missing = Vec::new();
        let mut spawns = 0;
        let mut clients = 0;
        for p in files {
            let rel = p.strip_prefix(&crates).expect("under crates");
            let rel = rel.to_string_lossy().replace('\\', "/");
            if !rel.contains("/src/")
                || not_the_shell.contains(&rel.as_str())
                || not_a_shell_crate.iter().any(|c| rel.starts_with(c))
            {
                continue;
            }
            let text = std::fs::read_to_string(&p).expect("a source file");
            // Tests start what they like.
            let shell = text.split("#[cfg(test)]\nmod ").next().unwrap_or_default();
            if !rel.starts_with("strand-auth/") {
                for hook in shell.split("Client::new(").skip(1) {
                    let args = hook.split(';').next().unwrap_or_default();
                    clients += 1;
                    if !args.contains("restore_in_child") {
                        missing.push(format!("{rel}: a Client::new without it"));
                    }
                }
            }
            let call = if rel.starts_with("strand-auth/") {
                "hook();"
            } else {
                "restore_in_child()"
            };
            spawns += shell
                .lines()
                .filter(|l| {
                    l.split("//")
                        .next()
                        .unwrap_or_default()
                        .contains("Command::new(")
                })
                .count();
            for line in unrestored_spawns(shell, call) {
                missing.push(format!("{rel}:{line}"));
            }
        }
        assert!(spawns >= 8, "the walk found {spawns} spawns");
        assert_eq!(clients, 2, "the auth helper's owners");
        assert_eq!(missing, Vec::<String>::new(), "no restore_in_child");
    }

    /// (gpu-first review) A variable strand set for itself goes back to
    /// what strand inherited: removed where it had none, its old value
    /// where it had one.
    #[test]
    fn a_program_gets_back_the_variables_strand_set_for_itself() {
        let own = [
            ("VK_LOADER_DRIVERS_DISABLE", None),
            ("STRAND_TEST_OWN", Some(OsString::from("theirs"))),
        ];
        let mut cmd = std::process::Command::new("true");
        give_back(&mut cmd, &own);
        let mut got: Vec<_> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                ("STRAND_TEST_OWN".into(), Some("theirs".into())),
                ("VK_LOADER_DRIVERS_DISABLE".into(), None),
            ]
        );
    }
}

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::*;

fn spec(program: &str, args: &[&str]) -> ChildSpec {
    ChildSpec {
        program: program.into(),
        args: args.iter().map(OsString::from).collect(),
        current_dir: std::env::temp_dir(),
        env_remove: Vec::new(),
        env_set: Vec::new(),
        stdin: Vec::new(),
        deadline: Duration::from_secs(60),
        max_output: 1 << 20,
    }
}

fn never() -> impl Fn() -> bool {
    || false
}

#[test]
#[cfg_attr(not(windows), ignore = "uses cmd.exe and findstr")]
fn proc_run_feeds_stdin_and_reads_both_outputs_to_the_end() {
    let mut s = spec("findstr", &["/r", "^"]);
    s.stdin = b"first line\r\nsecond line\r\n".to_vec();
    let out = run(&s, &never()).unwrap();
    assert!(out.status.success());
    assert!(out.complete());
    assert_eq!(out.stdout, b"first line\r\nsecond line\r\n");
    let out = run(&spec("cmd", &["/c", "echo oops 1>&2 & exit 3"]), &never()).unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("oops"));
    assert!(out.clone().require_complete().is_ok());
}

#[test]
#[cfg_attr(not(windows), ignore = "uses cmd.exe")]
fn proc_run_sets_and_removes_environment_variables() {
    let mut s = spec("cmd", &["/c", "echo [%EARSHOT_PROC_SET%][%PATHEXT_GONE%]"]);
    s.env_set.push(("EARSHOT_PROC_SET".into(), "here".into()));
    s.env_set.push(("PATHEXT_GONE".into(), "present".into()));
    s.env_remove.push("PATHEXT_GONE".into());
    // Set after the removal wins (documented order); a removal of an unset name is fine.
    let out = run(&s, &never()).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "[here][present]"
    );
    let mut s = spec("cmd", &["/c", "echo [%USERNAME%]"]);
    s.env_remove.push("USERNAME".into());
    let out = run(&s, &never()).unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[%USERNAME%]");
}

#[test]
#[cfg_attr(not(windows), ignore = "uses ping.exe")]
fn proc_run_kills_a_child_past_its_deadline() {
    let mut s = spec("ping", &["-n", "120", "127.0.0.1"]);
    s.deadline = Duration::from_millis(300);
    let started = Instant::now();
    let e = run(&s, &never()).unwrap_err();
    assert!(matches!(e, ChildError::TimedOut(_)), "{e}");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
}

/// A child that runs for two minutes unless it is killed, under `clock`, with a deadline of an
/// hour; its result when the run ends.
#[cfg(windows)]
fn long_run_on(clock: AwakeClock) -> mpsc::Receiver<Result<ChildOutput, ChildError>> {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let mut s = spec("ping", &["-n", "120", "127.0.0.1"]);
        s.deadline = Duration::from_secs(3600);
        let _ = done.send(run_on(&s, &|| false, &mut |_| true, &clock));
    });
    result
}

#[test]
#[cfg_attr(not(windows), ignore = "uses ping.exe")]
fn proc_run_deadline_counts_time_awake_not_time_asleep() {
    // T14.8: a child running when the computer goes to sleep is not killed for the hours it
    // slept; the deadline is time awake.
    #[cfg(windows)]
    {
        let timed_out = |r: Result<ChildOutput, ChildError>| {
            assert!(
                matches!(r, Err(ChildError::TimedOut(d)) if d == Duration::from_secs(3600)),
                "{r:?}"
            );
        };
        let guard = Duration::from_secs(60);
        let clock = HandClock::default();
        let result = long_run_on(clock.awake());
        clock.read_twice_more();
        clock.sleep(Duration::from_secs(8 * 3600));
        clock.read_twice_more();
        assert!(result.try_recv().is_err(), "killed for the time asleep");
        clock.advance(Duration::from_secs(3599));
        clock.read_twice_more();
        assert!(result.try_recv().is_err(), "killed short of its deadline");
        clock.advance(Duration::from_secs(1));
        timed_out(result.recv_timeout(guard).expect("the deadline never came"));

        // The negative control: on a clock that counts the sleep, as `Instant` does on Windows,
        // the same night kills the child.
        let clock = HandClock::default();
        let result = long_run_on(clock.wall());
        clock.read_twice_more();
        clock.sleep(Duration::from_secs(8 * 3600));
        timed_out(
            result
                .recv_timeout(guard)
                .expect("the sleep was not counted"),
        );
    }
}

#[test]
fn proc_awake_clock_reads_forward_and_never_trips_on_a_clock_that_went_back() {
    let clock = AwakeClock::system();
    let first = clock.now();
    assert!(clock.now() >= first);
    assert!(clock.since(first) < Duration::from_secs(60));
    // A reading from the future (a clock that went backwards since) is no time at all.
    assert_eq!(
        clock.since(first + Duration::from_secs(3600)),
        Duration::ZERO
    );
    let hand = HandClock::default();
    let (awake, wall) = (hand.awake(), hand.wall());
    hand.advance(Duration::from_secs(5));
    hand.sleep(Duration::from_secs(100));
    assert_eq!(awake.now(), Duration::from_secs(5));
    assert_eq!(wall.now(), Duration::from_secs(105));
    assert_eq!(awake.since(Duration::from_secs(2)), Duration::from_secs(3));
    // Each read of either clock counts, and two more are waited for.
    let reader = awake.clone();
    let reading = std::thread::spawn(move || {
        let _ = (reader.now(), reader.now());
    });
    hand.read_twice_more();
    reading.join().unwrap();
}

/// A fake of the system's two clocks for [`AwakeClock::falling_back`]: time awake in seconds
/// (0 reads as "cannot be read") and time since the clock was made, each set by the test.
fn falling_back_on(awake_s: &Arc<AtomicU64>, since_made_s: &Arc<AtomicU64>) -> AwakeClock {
    let (awake, since_made) = (Arc::clone(awake_s), Arc::clone(since_made_s));
    AwakeClock::falling_back(
        move || match awake.load(Ordering::SeqCst) {
            0 => None,
            s => Some(Duration::from_secs(s)),
        },
        move || Duration::from_secs(since_made.load(Ordering::SeqCst)),
    )
}

#[test]
fn proc_awake_clock_that_stops_answering_goes_on_so_a_limit_still_fires() {
    // T14.8 review: a clock that read zero once time awake could no longer be read never tripped
    // a limit, and a hung child or final pass was then never given up.
    let s = Duration::from_secs;
    let (awake, since_made) = (Arc::new(AtomicU64::new(500)), Arc::new(AtomicU64::new(0)));
    let clock = falling_back_on(&awake, &since_made);
    // Readable: time awake, whatever the other clock says (the computer slept 100 s).
    awake.store(520, Ordering::SeqCst);
    since_made.store(120, Ordering::SeqCst);
    let started = clock.now();
    assert_eq!(started, s(520));
    // It stops answering: on from its first reading by the other clock, never back to zero.
    awake.store(0, Ordering::SeqCst);
    assert_eq!(clock.now(), s(620));
    assert!(clock.now() >= started, "it never goes back");
    since_made.store(720, Ordering::SeqCst);
    assert_eq!(clock.since(started), s(700), "a limit fires");
    // It answers again, behind the clock by the sleep: the clock stays where it is and does
    // not step back.
    awake.store(1100, Ordering::SeqCst);
    assert_eq!(clock.now(), s(1220));
    since_made.store(730, Ordering::SeqCst);
    assert_eq!(clock.now(), s(1230));

    // Unreadable when the clock is made: the other clock for good, never a mix of the two.
    let (awake, since_made) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(7)));
    let clock = falling_back_on(&awake, &since_made);
    assert_eq!(clock.now(), s(7));
    awake.store(900, Ordering::SeqCst);
    since_made.store(9, Ordering::SeqCst);
    assert_eq!(clock.now(), s(9));
}

#[test]
#[cfg_attr(not(windows), ignore = "uses ping.exe")]
fn proc_run_kills_a_cancelled_child() {
    let flag = Arc::new(AtomicBool::new(false));
    let setter = Arc::clone(&flag);
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        setter.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();
    let e = run(&spec("ping", &["-n", "120", "127.0.0.1"]), &|| {
        flag.load(Ordering::SeqCst)
    })
    .unwrap_err();
    t.join().unwrap();
    assert!(matches!(e, ChildError::Cancelled), "{e}");
    assert!(started.elapsed() < Duration::from_secs(30));
    // Already cancelled: nothing starts.
    let e = run(&spec("no-such-program-earshot", &[]), &|| true).unwrap_err();
    assert!(matches!(e, ChildError::Cancelled));
}

#[test]
#[cfg_attr(not(windows), ignore = "uses cmd.exe")]
fn proc_run_marks_output_past_the_cap_incomplete() {
    let mut s = spec("cmd", &["/c", "echo 0123456789"]);
    s.max_output = 4;
    let out = run(&s, &never()).unwrap();
    assert_eq!(out.stdout, b"0123");
    assert!(!out.stdout_complete);
    assert!(out.stderr_complete);
    let e = out.require_complete().unwrap_err();
    assert!(
        matches!(
            e,
            ChildError::OutputIncomplete {
                stdout: false,
                stderr: true
            }
        ),
        "{e}"
    );
}

/// Processes whose parent was `pid` that still run (a query only, PowerShell CIM).
#[cfg(windows)]
fn children_of(pid: u32) -> Vec<u32> {
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!(
                "Get-CimInstance Win32_Process -Filter 'ParentProcessId={pid}' | ForEach-Object {{ $_.ProcessId }}"
            ),
        ])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

#[test]
#[cfg_attr(not(windows), ignore = "uses cmd.exe, ping.exe and PowerShell")]
fn proc_run_kills_a_grandchild_that_holds_the_output_open() {
    // cmd exits at once; the ping it started in the background inherits standard output and
    // keeps it open, so the output never ends by itself: the job is killed after the drain
    // wait, the output is not complete, and no child of cmd is left running.
    #[cfg(windows)]
    {
        let started = Instant::now();
        let mut cmd_pid = 0;
        let out = run_with(
            &spec(
                "cmd",
                &["/c", "start /b ping -n 60 127.0.0.1 >nul & echo done"],
            ),
            &never(),
            &mut |pid| {
                cmd_pid = pid;
                true
            },
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(30));
        assert!(!out.complete(), "{out:?}");
        assert_ne!(cmd_pid, 0);
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let left = children_of(cmd_pid);
            if left.is_empty() {
                break;
            }
            assert!(Instant::now() < until, "still running: {left:?}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

#[test]
#[cfg_attr(not(windows), ignore = "uses findstr")]
fn proc_run_with_a_refusal_writes_no_input_and_kills_the_child() {
    let mut s = spec("findstr", &["/r", "^"]);
    s.stdin = b"never read\r\n".to_vec();
    let mut asked = 0;
    let e = run_with(&s, &never(), &mut |_| {
        asked += 1;
        false
    })
    .unwrap_err();
    assert!(matches!(e, ChildError::Aborted), "{e}");
    assert_eq!(asked, 1);
}
#[test]
fn proc_run_reports_a_program_that_cannot_start() {
    let e = run(&spec("no-such-program-earshot-proc", &[]), &never()).unwrap_err();
    assert!(matches!(e, ChildError::Start(_)), "{e}");
}

#[test]
fn proc_read_capped_keeps_the_cap_and_drains_the_rest() {
    let (kept, complete) = read_capped(&b"abcdef"[..], 10);
    assert_eq!((kept.as_slice(), complete), (&b"abcdef"[..], true));
    let (kept, complete) = read_capped(&b"abcdef"[..], 6);
    assert_eq!((kept.as_slice(), complete), (&b"abcdef"[..], true));
    let (kept, complete) = read_capped(&b"abcdefg"[..], 6);
    assert_eq!((kept.as_slice(), complete), (&b"abcdef"[..], false));
}

// T14.67: the time-zone reader's portable parts (docs/sync-spec.md 18.5, tests 7 and 9).

#[test]
fn zone_range_check_comes_before_any_windows_call() {
    // The control: an ordinary instant (2026-01-15) is in range.
    assert_eq!(
        filetime_ticks(1_768_435_200_000),
        Some(1_768_435_200_000 * 10_000 + 116_444_736_000_000_000)
    );
    assert_eq!(filetime_ticks(0), Some(116_444_736_000_000_000));
    // Overflowing u64 while scaling, and above i64::MAX ticks.
    assert_eq!(filetime_ticks(u64::MAX), None);
    let most = (i64::MAX.unsigned_abs() - 116_444_736_000_000_000) / 10_000;
    assert!(filetime_ticks(most).is_some());
    assert_eq!(filetime_ticks(most + 1), None);
    assert_eq!(utc_offset_minutes_at(u64::MAX), None);
}

#[test]
fn zone_offsets_are_whole_minutes_within_fourteen_hours() {
    let minute = 600_000_000;
    let t = 1_000_000 * minute;
    assert_eq!(offset_minutes(t + 600 * minute, t), Some(600));
    assert_eq!(offset_minutes(t - 300 * minute, t), Some(-300));
    assert_eq!(offset_minutes(t, t), Some(0));
    assert_eq!(offset_minutes(t + 14 * 60 * minute, t), Some(840));
    assert_eq!(offset_minutes(t + (14 * 60 + 1) * minute, t), None);
    assert_eq!(offset_minutes(t - (14 * 60 + 1) * minute, t), None);
    assert_eq!(offset_minutes(t + minute / 2, t), None);
}

#[test]
fn zone_offsets_from_android_gmtoff_follow_the_same_rule() {
    // T10.4: bionic's seconds east of UTC through `offset_minutes`.
    let t = filetime_ticks(1_768_435_200_000).unwrap();
    assert_eq!(offset_from_gmtoff(t, 10 * 3600), Some(600));
    assert_eq!(offset_from_gmtoff(t, 5 * 3600 + 1800), Some(330));
    assert_eq!(offset_from_gmtoff(t, -4 * 3600), Some(-240));
    assert_eq!(offset_from_gmtoff(t, 0), Some(0));
    assert_eq!(offset_from_gmtoff(t, 30), None, "not whole minutes");
    assert_eq!(
        offset_from_gmtoff(t, 15 * 3600),
        None,
        "past fourteen hours"
    );
    assert_eq!(offset_from_gmtoff(0, -3600), None, "before the tick origin");
    assert_eq!(offset_from_gmtoff(t, i64::MAX), None);
}

#[cfg(not(any(windows, all(target_os = "android", target_pointer_width = "64"))))]
#[test]
fn zone_is_never_read_off_windows() {
    assert_eq!(utc_offset_minutes_at(1_768_435_200_000), None);
}

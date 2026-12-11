//! Manual Linux transfer comparison. Run the ignored test with --nocapture.
//! Set COOKIE_STREAM_BENCH_LEGACY to a pre-HTTP **debug** cookie binary
//! for the otherwise identical WebSocket control. COOKIE_STREAM_BENCH_DELAY_MS
//! injects one-way propagation delay on *both* HTTP and WS sockets. No external
//! services, privileged traffic shaping or changes to the host network.
#[cfg(target_os = "linux")]
mod linux {
    use super::super::{streaming_fixture::Pair, *};
    use cookie_agent_protocol::{FilesListParams, MachineName, ToolTerminationOutcome};
    use sha2::{Digest as _, Sha256};
    use std::time::Instant;

    fn metric(path: &str, field: &str) -> u64 {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .find_map(|line| {
                line.strip_prefix(field)?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            })
            .unwrap()
    }
    fn cpu_ms(pids: &[u32]) -> f64 {
        // SAFETY: sysconf reads a constant; no pointer arguments.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        let mut ticks = 0u64;
        for pid in pids {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            ticks += stat
                .rsplit_once(')')
                .unwrap()
                .1
                .split_whitespace()
                .skip(11)
                .take(2)
                .map(|s| s.parse::<u64>().unwrap())
                .sum::<u64>();
        }
        1000.0 * ticks as f64 / hz
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "manual file transfer latency and resource benchmark"]
    async fn compare_streaming_file_transfers() {
        let legacy = std::env::var_os("COOKIE_STREAM_BENCH_LEGACY");
        let runtime = legacy
            .as_deref()
            .unwrap_or(env!("CARGO_BIN_EXE_cookie").as_ref());
        let delay = std::env::var("COOKIE_STREAM_BENCH_DELAY_MS")
            .ok()
            .map_or(0, |s| s.parse::<u64>().unwrap());
        let pair = Pair::with_runtime(runtime.as_ref(), Duration::from_millis(delay)).await;
        let pids = pair
            .runtime_pids()
            .chain(std::iter::once(std::process::id()))
            .collect::<Vec<_>>();
        let sizes = std::env::var("COOKIE_STREAM_BENCH_KIB")
            .unwrap_or_else(|_| "64,256,1024,4096,16384".into());
        let rounds = std::env::var("COOKIE_STREAM_BENCH_ROUNDS")
            .ok()
            .map_or(3, |s| s.parse::<usize>().unwrap());
        let mut block = [0u8; 65536];
        let mut x = 1u32;
        for chunk in block.chunks_exact_mut(4) {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            chunk.copy_from_slice(&x.to_le_bytes());
        }
        for count in sizes.split(',').map(|s| s.parse::<usize>().unwrap() * 1024) {
            let mut file = fs::File::create(pair.source_dir.join("src.bin")).unwrap();
            for start in (0..count).step_by(block.len()) {
                file.write_all(&block[..(count - start).min(block.len())])
                    .unwrap();
            }
            drop(file);
            let expected = Sha256::digest(fs::read(pair.source_dir.join("src.bin")).unwrap());
            for round in 0..rounds {
                let output = format!("out-{count}-{round}.bin");
                let (_, mut events) = pair
                    .fixture
                    .engine
                    .subscribe(pair.session, None)
                    .await
                    .unwrap();
                let measure = async {
                    let mut active = None;
                    while let Some(msg) = events.recv().await {
                        if let EventSubscriptionMessage::Event { event } = msg {
                            match &event.payload {
                                EventPayload::ToolCallStarted { start } => {
                                    active = Some((
                                        event.run_id,
                                        start.tool_call_id.clone(),
                                        Instant::now(),
                                    ))
                                }
                                EventPayload::ToolCallTerminated { termination } => {
                                    assert_eq!(
                                        termination.outcome,
                                        ToolTerminationOutcome::Completed,
                                        "{:?}",
                                        termination.error
                                    );
                                    let (run, call, start) = active.take().unwrap();
                                    assert_eq!(event.run_id, run);
                                    assert_eq!(termination.tool_call_id, call);
                                    return start.elapsed();
                                }
                                _ => {}
                            }
                        }
                    }
                    panic!("lost tool event")
                };
                let before = pair.http_legs();
                let rss = || metric("/proc/self/status", "VmRSS:");
                let base_rss = rss();
                let mut peak = base_rss;
                let cpu = cpu_ms(&pids);
                let writes = metric("/proc/self/io", "write_bytes:");
                let mut probes = Vec::new();
                let probe = async {
                    loop {
                        peak = peak.max(rss());
                        let start = Instant::now();
                        pair.fixture
                            .engine
                            .files_list(FilesListParams {
                                machine: Some(MachineName::new(&pair.source_machine).unwrap()),
                                runtime: None,
                                session: Some(pair.session),
                                path: pair.source_dir.to_str().unwrap().into(),
                                hidden: false,
                                filter: None,
                                folders_only: false,
                                marks: false,
                            })
                            .await
                            .unwrap();
                        probes.push(start.elapsed().as_secs_f64() * 1000.0);
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                };
                let run = async { tokio::join!(pair.copy("src.bin", &output, false), measure) };
                let (reply, elapsed) = tokio::select! {value=run=>value,()=probe=>unreachable!()};
                let cpu = cpu_ms(&pids) - cpu;
                let writes = metric("/proc/self/io", "write_bytes:") - writes;
                assert_eq!(
                    Sha256::digest(fs::read(pair.destination_dir.join(&output)).unwrap()),
                    expected
                );
                assert!(reply.contains(&format!("{expected:x}")));
                let after = pair.http_legs();
                let puts = after.0 - before.0;
                let gets = after.1 - before.1;
                let expect_http = usize::from(legacy.is_none() && count >= 1024 * 1024);
                assert_eq!((puts, gets), (expect_http, expect_http));
                probes.sort_by(f64::total_cmp);
                eprintln!(
                    "stream_bench bytes={count} round={round} one_way_ms={delay} http_puts={puts} http_gets={gets} tool_ms={:.2} cpu_ms={cpu:.0} sampled_daemon_rss_growth_kib={} daemon_write_bytes={writes} control_samples={} control_p95_ms={:.2}",
                    elapsed.as_secs_f64() * 1000.0,
                    peak - base_rss,
                    probes.len(),
                    probes
                        .get((probes.len() * 95).div_ceil(100).saturating_sub(1))
                        .unwrap_or(&f64::NAN)
                );
            }
        }
        pair.shutdown().await;
    }
}

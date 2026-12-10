// Included directly in native::candidate_flow_tests. Mock the retained worker
// and sustained server at their separate boundaries, not the frontier itself.
const FRONTIER_HISTORY: [u32; 2] = [15, 10];
const FRONTIER_BASELINE: [u32; 2] = [16, 9];
const FRONTIER_HEALTHY_CTX: u32 = 143_360;
const FRONTIER_SMALL_CTX: u32 = 65_536;
const FRONTIER_BOUNDARY_CTX: u32 = 133_888;
const FRONTIER_SHORT: [u32; 2] = [1024, 16];
const FRONTIER_SUSTAINED: [u32; 2] = INTERACTIVE_SHAPE;
const FRONTIER_GPU_BYTES: [u64; 2] = [12 * GIB, 8 * GIB];

#[derive(Debug)]
enum FrontierEvent {
    Screen { split: Vec<u32>, mode: String },
    Sustained(AdaptiveCandidate),
}

async fn run_frontier_fixture(fail_leaders: bool) -> (SearchSelection, Vec<FrontierEvent>) {
    let dir = tempfile::tempdir().unwrap();
    let report = AttemptHandle::start(dir.path(), "cold-frontier");
    let seeds = [crate::model_profiles::PlacementSeed {
        context: FRONTIER_HEALTHY_CTX,
        tensor_split: vec![0.6, 0.4],
        mmap: false,
    }];
    let free = vec![16 * GIB, 9097 * 1_048_576];
    assert_eq!(proportional_split(25, &free).as_deref(), Some(&FRONTIER_BASELINE[..]));
    let host = Some(32 * GIB);
    let idle = BenchmarkEnvironment {
        pool: ContentionSnapshot::default(),
        gpu_utilization: Some(vec![0, 0]),
    };
    let events = Mutex::new(Vec::new());
    let result = run_candidate_flow(
        SearchInput {requested_minimum:0,
            baseline: &FRONTIER_BASELINE,
            native_proportional: None,
            devices: &DEVICES,
            contexts: adaptive_contexts(8192, true, 1_048_576, 1, &seeds, 0),
            seeds: &seeds,
            mode: "none".into(),
            explicit_pipeline: Some(false),
            recommended: true,
            // Leave RAM recovery authorized in the failure case so staying
            // at full residency is an observable ordering decision.
            policy: if fail_leaders { "light" } else { "off" },
            slots: 1,
            workload: FRONTIER_SUSTAINED,
            prior: None,
            requested: false,
            initial_free: free.clone(),
            initial_host: host,
            rejected: &[],
            recheck: &[],
        },
        &report,
        &|| false,
        || async { Ok((free.clone(), host)) },
        || async { idle.clone() },
        |family,history,_minimum_history| {
            let events = &events;
            async move {
                let first = &family[0];
                assert!(family.iter().all(|c| c.split == first.split
                    && c.mmap == "none" && c.pipeline == Some(false)));
                events.lock().unwrap().push(FrontierEvent::Screen {
                    split: first.split.clone(),
                    mode: first.mmap.clone(),
                });
                let mut finalists = Vec::new();
                let mut screen = |context, slowdown| {
                    let mut candidate = first.clone();
                    candidate.context = context;
                    assert_eq!(history.contains(&candidate), first.split == FRONTIER_HISTORY
                        && first.mmap == "none" && context == FRONTIER_HEALTHY_CTX);
                    // Scripted elapsed seconds for just this short workload.
                    // Equal allocation floors leave no memory tradeoff. The
                    // 143360 candidate is strictly faster in each component
                    // than 65536 and 133888 within the requested mode.
                    finalists.push(ScreenedCandidate {
                        candidate,
                        pipeline: false,
                        draft_pipeline: None,
                        batch: [512, 512],
                        shape: FRONTIER_SHORT,
                        prefill_seconds: f64::from(FRONTIER_SHORT[0]) / 33.56 * slowdown,
                        decode_seconds: f64::from(FRONTIER_SHORT[1]) / 58.55 * slowdown,
                        gpu_bytes: FRONTIER_GPU_BYTES.to_vec(),
                        host_bytes: GIB,
                    });
                };
                if first.split == FRONTIER_HISTORY {
                    assert!(family.iter().any(|c| c.context == 512));
                    // Return the exploratory proof first; the mock must not
                    // do the production ranking or prune it for the flow.
                    screen(FRONTIER_SMALL_CTX, 2.0);
                    screen(FRONTIER_HEALTHY_CTX, 1.0);
                } else if first.split == FRONTIER_BASELINE {
                    // The retained worker can refine off the halving ladder.
                    screen(FRONTIER_BOUNDARY_CTX, 3.0);
                }
                let rejected = finalists.is_empty();
                Ok(DiscoveryOutcome { finalists, unresolved: false, rejected, ..Default::default() })
            }
        },
        |candidate, free, _, historical| {
            let events = &events;
            let idle = &idle;
            async move {
                let leader = candidate.split == FRONTIER_HISTORY && candidate.context == FRONTIER_HEALTHY_CTX;
                assert_eq!(candidate.pipeline, Some(false));
                assert_eq!(historical, leader && candidate.mmap == "none");
                let id = {
                    let mut events = events.lock().unwrap();
                    events.push(FrontierEvent::Sustained(candidate.clone()));
                    format!("frontier-{}", events.len())
                };
                if fail_leaders && leader {
                    return Ok(TrialOutcome::Failed { oom: true });
                }
                let (prefill, decode) = match (candidate.split.as_slice(), candidate.context, candidate.mmap.as_str()) {
                    ([15, 10], FRONTIER_HEALTHY_CTX, "none") => (33.56, 58.55),
                    ([15, 10], FRONTIER_SMALL_CTX, "none") => (17.0, 29.0),
                    ([16, 9], FRONTIER_BOUNDARY_CTX, "none") => (11.0, 19.0),
                    _ => panic!("sustained launch for unscreened geometry: {candidate:?}"),
                };
                // Any variance-driven repeats return identical paired rates
                // in the same observed environment, but with distinct IDs.
                let mut rate = single_rate(&candidate, &free, decode, id, idle.clone());
                rate.prefill_tps = prefill;
                rate.sample_pairs[0].prefill_tps = prefill;
                for (memory, used) in rate.memory.iter_mut().zip(FRONTIER_GPU_BYTES) {
                    memory.min_free_bytes = memory.start_free_bytes - used;
                }
                rate.allocated_gpu_mib_lower_bound = FRONTIER_GPU_BYTES.iter()
                    .map(|&bytes| bytes as f64 / 1_048_576.0).collect();
                Ok(TrialOutcome::Verified(rate))
            }
        },
        |_| Ok(()),
    ).await;
    let events = events.into_inner().unwrap();
    let result = result.unwrap_or_else(|error| panic!("{error}; events: {events:?}"));
    (result, events)
}

fn assert_frontier_seed_screens_before_proof(events: &[FrontierEvent]) -> usize {
    let first_proof = events.iter().position(|event| matches!(event, FrontierEvent::Sustained(_)))
        .expect("expected a sustained launch");
    let mut screens = events[..first_proof].iter().map(|event| match event {
        FrontierEvent::Screen { split, mode } => (split.as_slice(), mode.as_str()),
        FrontierEvent::Sustained(_) => unreachable!(),
    }).collect::<Vec<_>>();
    screens.sort_unstable();
    assert_eq!(screens, vec![
        (&FRONTIER_HISTORY[..], "none"),
        (&FRONTIER_BASELINE[..], "none"),
    ], "events: {events:?}");
    first_proof
}

#[tokio::test]
async fn cold_frontier_screens_seed_splits_before_measuring_only_requested_mode_leader() {
    let (result, events) = run_frontier_fixture(false).await;
    let first_proof = assert_frontier_seed_screens_before_proof(&events);
    let mut first_modes = HashSet::new();
    let mut repeats = 0;
    for event in &events[first_proof..] {
        let FrontierEvent::Sustained(candidate) = event else {
            panic!("unexpected refinement (including 14:11) after seed discovery: {events:?}");
        };
        assert_eq!(candidate.split, FRONTIER_HISTORY, "events: {events:?}");
        assert_eq!(candidate.context, FRONTIER_HEALTHY_CTX, "events: {events:?}");
        if !first_modes.insert(candidate.mmap.as_str()) {
            repeats += 1;
        }
    }
    assert_eq!(first_modes, HashSet::from(["none"]));
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows.iter().map(|r| r.sample_pairs.len()).sum::<usize>(), 1 + repeats);
    assert!(!result.reused);
    assert_eq!(result.row.split, FRONTIER_HISTORY);
    assert_eq!(result.row.context, FRONTIER_HEALTHY_CTX);
    assert_eq!(result.row.load_mode.as_deref(), Some("none"));
    assert_eq!(result.row.pipeline_parallelism, Some(false));
    assert!((result.row.prefill_tps - 33.56).abs() < 1e-9);
    assert!((result.row.decode_tps - 58.55).abs() < 1e-9);
    assert!(result.rows.iter().flat_map(|r| &r.sample_pairs)
        .all(|sample| sample.conditions.shape == FRONTIER_SUSTAINED));
}

#[tokio::test]
async fn cold_frontier_tries_screened_deferred_proof_after_leaders_fail_before_expanding() {
    let (result, events) = run_frontier_fixture(true).await;
    let first_proof = assert_frontier_seed_screens_before_proof(&events);
    let fallback = events.iter().position(|event| matches!(event,
        FrontierEvent::Sustained(c) if matches!(c.context, FRONTIER_SMALL_CTX | FRONTIER_BOUNDARY_CTX)
    )).expect("failed sustained leaders must expose an already-screened alternative");
    let failed_modes = events[first_proof..fallback].iter().map(|event| match event {
        FrontierEvent::Sustained(c) => {
            assert_eq!(c.split, FRONTIER_HISTORY);
            assert_eq!(c.context, FRONTIER_HEALTHY_CTX);
            c.mmap.as_str()
        }
        FrontierEvent::Screen { .. } => panic!("searched again before attempting a screened fallback: {events:?}"),
    }).collect::<Vec<_>>();
    assert_eq!(failed_modes.len(), 1, "events: {events:?}");
    assert_eq!(failed_modes.into_iter().collect::<HashSet<_>>(), HashSet::from(["none"]));
    assert!(events.iter().all(|event| match event {
        FrontierEvent::Screen { split, .. } => split.iter().sum::<u32>() == 25,
        FrontierEvent::Sustained(c) => c.split.iter().sum::<u32>() == 25,
    }), "RAM recovery is unnecessary after a screened full-GPU alternative passes: {events:?}");
    assert!(!result.reused);
    assert!(matches!(result.row.context, FRONTIER_SMALL_CTX | FRONTIER_BOUNDARY_CTX));
    assert!(events[fallback..].iter().any(|event| matches!(event,
        FrontierEvent::Sustained(c) if c.context == result.row.context && c.split == result.row.split
            && Some(c.mmap.as_str()) == result.row.load_mode.as_deref()
    )));
    assert!(result.row.is_qualified());
    assert!(result.rows.iter().all(|r| r.context != FRONTIER_HEALTHY_CTX));
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum StandbyCase { LiveBudget, AutoMismatch, ShortTradeoff, SlowSustained, Dominated }

async fn check_standby(case: StandbyCase) {
    use std::cell::Cell;
    let dir = tempfile::tempdir().unwrap();
    let report = AttemptHandle::start(dir.path(), "standby-flow");
    let seeds = [crate::model_profiles::PlacementSeed {
        context: FRONTIER_HEALTHY_CTX, tensor_split: vec![0.6, 0.4], mmap: false,
    }];
    let initial = vec![16 * GIB, 9097 * 1048576];
    let tight = 7 * GIB + GIB / 2;
    let floor = [12 * GIB, 7 * GIB];
    let host = Some(32 * GIB);
    let auto = case == StandbyCase::AutoMismatch;
    let requested = if auto { None } else { Some(false) };
    let measured = Cell::new(false);
    let seq = Cell::new(0);
    let idle = BenchmarkEnvironment { pool: Default::default(), gpu_utilization: Some(vec![0, 0]) };
    let result = run_candidate_flow(SearchInput {requested_minimum:0,
        baseline: &FRONTIER_BASELINE, native_proportional: None, devices: &DEVICES,
        contexts: adaptive_contexts(8192, true, 1_048_576, 1, &seeds, 0), seeds: &seeds,
        mode: "none".into(), explicit_pipeline: requested, recommended: true,
        policy: "off", slots: 1, workload: FRONTIER_SUSTAINED, prior: None, requested: false,
        initial_free: initial.clone(), initial_host: host, rejected: &[], recheck: &[],
    }, &report, &||false, || async {
        let mut free = initial.clone();
        if case == StandbyCase::LiveBudget && measured.get() { free[1] = tight; }
        Ok((free, host))
    }, || async {idle.clone()}, |family,history,_minimum_history| async move {
        if family[0].split != FRONTIER_HISTORY { return Ok(DiscoveryOutcome { rejected: true, ..Default::default() }); }
        let screen = |ctx| {
            let mut c = family[0].clone(); c.context=ctx; assert_eq!(c.pipeline,requested);
            assert_eq!(history.contains(&c), ctx == FRONTIER_HEALTHY_CTX);
            let mut p = screened_fixture(c.clone());
            p.pipeline = auto;
            p.gpu_bytes = floor.to_vec();
            p
        };
        let boundary = screen(FRONTIER_HEALTHY_CTX);
        let mut small = screen(FRONTIER_SMALL_CTX);
        small.prefill_seconds = 3.0;
        small.decode_seconds = if case == StandbyCase::ShortTradeoff {0.16} else {0.64};
        Ok(DiscoveryOutcome { finalists: vec![boundary], standby: vec![small], ..Default::default() })
    }, |c,free,_,_| {
        let (measured,seq,idle) = (&measured,&seq,&idle);
        async move {
            assert_eq!(c.split, FRONTIER_HISTORY);
            let small = c.context == FRONTIER_SMALL_CTX;
            if small {
                assert_ne!(case, StandbyCase::Dominated, "launched despite a live, faster sustained witness");
                assert!(measured.get(), "the historical baseline was never measured");
                if case == StandbyCase::LiveBudget { assert_eq!(free[1], tight); }
            } else { assert_eq!(c.context, FRONTIER_HEALTHY_CTX); }
            let mut observed = floor;
            if case == StandbyCase::LiveBudget && !small { observed[1] = 8 * GIB; }
            if observed.iter().zip(&free).any(|(n,f)| n>f) { return Ok(TrialOutcome::Failed{oom:true}); }
            let tag = if small {"standby"} else {"representative"};
            let decode = match (case,small) {
                (StandbyCase::LiveBudget,true) => 20., (StandbyCase::SlowSustained,false) => 10.,
                (_,true) => 100., (_,false) => 25.,
            };
            seq.set(seq.get()+1);
            let mut rate = single_rate(&c,&free,decode,format!("{tag}-{}",seq.get()),idle.clone());
            if small { rate.prefill_tps=250.; rate.sample_pairs[0].prefill_tps=250.; }
            rate.pipeline_parallelism=Some(auto && small);
            // LiveBudget must represent a genuine measured allocation increase
            // over the initial screen, not unrelated global VRAM consumption.
            let native = if case == StandbyCase::LiveBudget && !small { observed } else { floor };
            rate.allocated_gpu_mib_lower_bound=native.map(|n|n as f64/1048576.).to_vec();
            for (m,n) in rate.memory.iter_mut().zip(observed) {m.min_free_bytes=m.start_free_bytes-n;}
            if !small {measured.set(true);}
            Ok(TrialOutcome::Verified(rate))
        }
    }, |_|Ok(())).await.unwrap_or_else(|err|panic!("{case:?}: {err}"));
    let small = case != StandbyCase::Dominated;
    assert!(measured.get() && !result.reused && result.row.is_qualified());
    assert_eq!(result.row.context, if small {FRONTIER_SMALL_CTX} else {FRONTIER_HEALTHY_CTX});
    assert_eq!(result.row.pipeline_parallelism, Some(auto && small));
    assert!(result.row.sample_pairs.iter().any(|s|s.id.starts_with(if small {"standby-"}else{"representative-"})));
    assert!(result.row.sample_pairs.iter().all(|s|s.conditions.shape==FRONTIER_SUSTAINED));
}

#[tokio::test]
async fn standby_recovers_when_measured_representative_exceeds_live_budget() {check_standby(StandbyCase::LiveBudget).await;}
#[tokio::test]
async fn standby_recovers_when_auto_pipeline_differs_from_retained_proof() {check_standby(StandbyCase::AutoMismatch).await;}
#[tokio::test]
async fn standby_with_opposing_short_timings_can_win_sustained_workload() {check_standby(StandbyCase::ShortTradeoff).await;}
#[tokio::test]
async fn standby_recovers_when_sustained_witness_is_slower_than_its_projection() {check_standby(StandbyCase::SlowSustained).await;}
#[tokio::test]
async fn verified_faster_fitting_representative_defers_dominated_standby() {check_standby(StandbyCase::Dominated).await;}

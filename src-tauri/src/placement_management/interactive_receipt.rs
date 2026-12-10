// Included inside placement_management::native. The caller must pass the screen
// validated for this exact worker invocation, never a cached/equivalent screen.

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RetainedActualSplit {
    total: u32,
    devices: std::collections::BTreeMap<String,u32>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RetainedComparisonReceipt {
    status: String,
    sample_id: u64,
    prompt_tokens: u32,
    generated_tokens: u32,
    prompt_token_ids: Vec<i32>,
    tokens: Vec<i32>,
    init_seconds: f64,
    prefill_seconds: f64,
    decode_seconds: f64,
    free_seconds: f64,
    context: u32,
    slot_context: u32,
    cache_k: String,
    cache_v: String,
    unified: bool,
    // Required key: null means Auto, not an omitted attestation.
    requested_pipeline: Value,
    pipeline: bool,
    effective_batch: u32,
    effective_ubatch: u32,
    projector_retained: Option<bool>,
    projector_geometry: Option<Value>,
    // Included in host_allocation; reported separately to attest live projector accounting.
    projector_host_bytes: Option<u64>,
    actual_split: RetainedActualSplit,
    host_model_bytes: u64,
    host_allocation: u64,
    file_backed_lookup_bytes: Option<u64>,
    file_backed_model_bytes: Option<u64>,
    // Recollected from the live context after the final synchronized decode;
    // name/PCI must come from the backend, not the request or the screen.
    allocation: Vec<RetainedAllocation>,
    free_before: Vec<u64>,
    free_allocated: Vec<u64>,
    free_executed: Vec<u64>,
    free_after: Vec<u64>,
}

fn retained_comparison_rate(
    value: &Value,
    screen: &ContextScreen,
    candidate: &AdaptiveCandidate,
    plan: &ContextBatchPlan,
    metadata: &[ContextMemoryRow],
    free: &[u64],
    host: Option<u64>,
    conditions: &BenchmarkConditions,
) -> Result<Rate, String> {
    let receipt: RetainedComparisonReceipt = serde_json::from_value(value.clone())
        .map_err(|e| format!("Invalid retained comparison receipt: {e}"))?;
    let proof = plan.probe.as_ref().ok_or("Missing retained comparison PCI budget")?;
    let request = proof.interactive.as_ref().ok_or("Missing interactive comparison request")?;
    let [prompt, generated] = INTERACTIVE_SHAPE;
    if receipt.status != "measured"
        || receipt.sample_id == 0
        || plan.schema != 5
        || [request.prompt_tokens, request.generated_tokens] != INTERACTIVE_SHAPE
        || [receipt.prompt_tokens, receipt.generated_tokens] != INTERACTIVE_SHAPE
        || receipt.prompt_token_ids.len() != prompt as usize
        || receipt.tokens.len() != generated as usize
        || receipt.prompt_token_ids.iter().chain(&receipt.tokens).any(|&id| id < 0)
        || conditions.shape != INTERACTIVE_SHAPE
        || conditions.after.is_none()
    {
        return Err("Incomplete retained comparison workload or conditions".into());
    }
    let prefill_tps = f64::from(prompt) / receipt.prefill_seconds;
    let decode_tps = f64::from(generated) / receipt.decode_seconds;
    if [receipt.init_seconds, receipt.prefill_seconds, receipt.decode_seconds,
            receipt.free_seconds, prefill_tps, decode_tps].iter().any(|&n| !n.is_finite() || n <= 0.0)
    {
        return Err("Invalid retained comparison timings".into());
    }

    let arg = |flag: &str| {
        plan.args.windows(2).find_map(|p| {
            (canonical_flag(&p[0]) == flag).then_some(p[1].as_str())
        })
    };
    if screen.status != "screened"
        || screen.mtp.is_some()
        || screen.draft_pipeline.is_some()
        || arg("--spec-type").is_some_and(|v| v != "none")
        || plan.args.iter().any(|a| canonical_flag(a).starts_with("--spec-draft"))
    {
        return Err("Retained comparison requires a directly executed non-speculative screen".into());
    }
    let requested = plan.candidates.iter().find(|c| {
        c.context == candidate.context && c.pipeline == candidate.pipeline
            && c.cache_k == screen.cache_k && c.cache_v == screen.cache_v && c.unified == screen.unified
    }).or_else(|| {
        // The caller has validated this screen as an observed midpoint of
        // this exact batch. Refinement inherits the original KV geometry.
        let alignment=proof.refine_alignment.filter(|&a|a>0)?;
        let first=plan.candidates.first()?;
        (candidate.context%alignment==0 && screen.context==candidate.context
            && screen.requested_pipeline==candidate.pipeline
            && first.cache_k==screen.cache_k && first.cache_v==screen.cache_v && first.unified==screen.unified)
            .then_some(first)
    });
    let Some(requested)=requested else {
        return Err("Retained comparison candidate is not in the exact invocation".into());
    };
    let numeric_arg = |flag: &str| arg(flag).and_then(|v| v.parse::<u32>().ok()).filter(|&v| v > 0);
    let slots = numeric_arg("--parallel").ok_or("Missing retained comparison parallel geometry")?;
    let batch = numeric_arg("--batch-size").ok_or("Missing retained comparison batch geometry")?;
    let ubatch = numeric_arg("--ubatch-size").ok_or("Missing retained comparison ubatch geometry")?;
    let divisor = if requested.unified { 1 } else { slots };
    if receipt.context != candidate.context || receipt.context != screen.context
        || receipt.context % divisor != 0 || receipt.slot_context != receipt.context / divisor
        || receipt.slot_context < prompt + generated || Some(receipt.slot_context) != screen.slot_context
        || receipt.cache_k != requested.cache_k || receipt.cache_v != requested.cache_v
        || receipt.unified != requested.unified
        || receipt.requested_pipeline != serde_json::json!(candidate.pipeline)
        || screen.requested_pipeline != candidate.pipeline
        || candidate.pipeline.is_some_and(|p| p != receipt.pipeline)
        || screen.pipeline != Some(receipt.pipeline)
        || screen.effective_batch != Some(receipt.effective_batch)
        || screen.effective_ubatch != Some(receipt.effective_ubatch)
        || receipt.effective_batch == 0 || ubatch > batch
        || (receipt.effective_batch != batch && receipt.effective_batch != batch.min(receipt.context))
        || receipt.effective_ubatch != ubatch.min(receipt.effective_batch)
    {
        return Err("Retained comparison effective geometry mismatch".into());
    }
    if arg("--mmproj").is_some() {
        if receipt.projector_retained.is_none()
            || screen.projector_retained.is_none()
            || receipt.projector_geometry != screen.projector_geometry
            || !valid_projector_execution_geometry(receipt.projector_geometry.as_ref())
            || screen.projector_host_bytes.is_none()
            || receipt.projector_host_bytes.is_none()
            || receipt.projector_geometry.as_ref().and_then(|g| g.get("effectiveUbatch"))
                .and_then(Value::as_u64) != Some(u64::from(receipt.effective_ubatch))
        {
            return Err("Retained comparison projector geometry mismatch".into());
        }
    } else if receipt.projector_retained.is_some() || receipt.projector_geometry.is_some()
        || screen.projector_retained.is_some() || screen.projector_geometry.is_some()
        || receipt.projector_host_bytes.is_some() || screen.projector_host_bytes.is_some()
        || receipt.allocation.iter().any(|d|d.projector_bytes.is_some())
        || screen.allocation.as_ref().is_some_and(|a|a.iter().any(|d|d.projector_bytes.is_some()))
    {
        return Err("Unexpected retained comparison projector".into());
    }

    let proof = plan.probe.as_ref().ok_or("Missing retained comparison PCI budget")?;
    let screened = screen.allocation.as_ref().ok_or("Missing screen allocation proof")?;
    let screen_allocated = screen.free_allocated.as_ref().ok_or("Missing screen allocation telemetry")?;
    let screen_executed = screen.free_executed.as_ref().ok_or("Missing screen execution telemetry")?;
    let n = free.len();
    if n == 0 || [proof.devices.len(), screened.len(), receipt.allocation.len(),
        screen_allocated.len(), screen_executed.len(), receipt.free_before.len(), receipt.free_allocated.len(),
        receipt.free_executed.len(), receipt.free_after.len(), candidate.split.len()]
        .into_iter().any(|len| len != n)
    {
        return Err("Incomplete retained comparison device or memory evidence".into());
    }
    // The runtime reports actual per-device counts by name, including CPU.
    // Normalize by the independently validated PCI-budget order.
    let actual_split:Vec<u32>=proof.devices.iter().map(|d|
        receipt.actual_split.devices.get(&d.name).copied().unwrap_or(0)).collect();
    let reported_total=receipt.actual_split.devices.values().try_fold(0u32,|sum,&v|sum.checked_add(v));
    let layers = candidate.split.iter().try_fold(0u32, |sum, &n| sum.checked_add(n));
    if actual_split != candidate.split || layers.is_none()
        || receipt.actual_split.total==0 || reported_total!=Some(receipt.actual_split.total)
        || receipt.actual_split.devices.keys().any(|k|k!="CPU" && !proof.devices.iter().any(|d|&d.name==k))
        || layers == Some(0) || layers != numeric_arg("--n-gpu-layers")
        || arg("--tensor-split") != Some(split_arg(&candidate.split).as_str())
        || !matches!(candidate.mmap.as_str(), "none" | "mmap")
        || arg("--load-mode") != Some(candidate.mmap.as_str())
        || !arg("--device").is_some_and(|v| v.split(',').eq(proof.devices.iter().map(|d| d.name.as_str())))
    {
        return Err("Retained comparison actual split or load mode mismatch".into());
    }

    // Exact metadata rows refer to this split. Bytes from the native buffer
    // API can be compared exactly; the log-only path's MiB tolerance is not
    // appropriate here. Do not copy any metadata bytes into the Rate.
    let mut expected = std::collections::HashMap::new();
    for row in metadata {
        if expected.insert(row.name.as_str(), row.model).is_some() {
            return Err("Duplicate retained comparison metadata device".into());
        }
    }
    if expected.len() != n + 1 || expected.get("Host") != Some(&receipt.host_model_bytes) {
        return Err("Retained comparison host model buffer mismatch".into());
    }
    let metadata_lookup=metadata.iter().find(|r|r.name=="Host").and_then(|r|r.file_backed_lookup_bytes);
    if receipt.file_backed_lookup_bytes!=screen.file_backed_lookup_bytes || receipt.file_backed_lookup_bytes!=metadata_lookup
        || (arg("--lazy-mode")==Some("hybrid") && !metadata_lookup.is_some_and(|b|b>0))
        || (matches!(arg("--lazy-mode"),Some("ram"|"off")) && metadata_lookup.is_some_and(|b|b!=0)) {
        return Err("Retained comparison file-backed lookup allocation mismatch".into());
    }
    let metadata_mapped=metadata.iter().find(|r|r.name=="Host").and_then(|r|r.file_backed_model_bytes);
    if receipt.file_backed_model_bytes!=screen.file_backed_model_bytes || receipt.file_backed_model_bytes!=metadata_mapped
        || (candidate.mmap=="none" && metadata_mapped.is_some_and(|b|b!=0)) {
        return Err("Retained comparison ordinary mapped model bytes mismatch".into());
    }
    let resident_model=receipt.host_model_bytes.checked_sub(metadata_mapped.unwrap_or(0))
        .ok_or("Mapped model bytes exceed total host model bytes")?;
    let projector=arg("--mmproj").is_some();
    let projector_host=receipt.projector_host_bytes.unwrap_or(0);
    let screened_host=screen.host_allocation.ok_or("Missing screen host allocation proof")?;
    // Both receipts already include their live projector bytes. Do not count twice.
    let host_required=receipt.host_allocation.max(screened_host);
    if receipt.host_allocation.checked_sub(projector_host).is_none_or(|n|n<resident_model)
        || screened_host.checked_sub(screen.projector_host_bytes.unwrap_or(0)).is_none_or(|n|n<resident_model)
        || (projector && (receipt.allocation.iter().any(|a|a.projector_bytes.is_none())
            || screened.iter().any(|a|a.projector_bytes.is_none())
            || (projector_host==0 && receipt.allocation.iter().all(|a|a.projector_bytes==Some(0)))
            || (screen.projector_host_bytes==Some(0) && screened.iter().all(|a|a.projector_bytes==Some(0)))))
        || !host.is_some_and(|available| host_required <= available)
    {
        return Err("Retained comparison host allocation exceeds budget or lacks proof".into());
    }

    let mut allocation_pci = Vec::with_capacity(n);
    let mut gpu_model_mib = Vec::with_capacity(n);
    let mut allocated_gpu_mib_lower_bound = Vec::with_capacity(n);
    let mut memory = Vec::with_capacity(n);
    let mut names = HashSet::new();
    let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
    for (i, (&start, budget)) in free.iter().zip(&proof.devices).enumerate() {
        let actual = &receipt.allocation[i];
        let prior = &screened[i];
        let pci = pci_id(&actual.pci).ok_or("Missing valid post-inference PCI identity")?;
        if budget.name == "Host" || !names.insert(budget.name.as_str())
            || actual.name != budget.name || prior.name != budget.name
            || Some(pci) != pci_id(&budget.pci) || Some(pci) != pci_id(&prior.pci)
            || allocation_pci.contains(&pci)
        {
            return Err("Retained comparison post-inference PCI order mismatch".into());
        }
        if expected.get(budget.name.as_str()) != Some(&actual.model_bytes)
            || actual.model_bytes != prior.model_bytes
            || (actual_split[i] != 0 && actual.model_bytes == 0)
        {
            return Err("Retained comparison GPU model buffer mismatch".into());
        }
        let live = actual.lower_bound().ok_or("Retained comparison GPU allocation overflow")?;
        let screened = prior.lower_bound().ok_or("Retained screen GPU allocation overflow")?;
        let lower = live.max(screened);
        // Both native and Rust admission account for nvidia-smi's whole-MiB
        // telemetry precision; do not invent a stricter byte-level veto here.
        if lower > start.saturating_add(1048576) || lower > budget.dedicated_free.saturating_add(1048576) {
            return Err("Retained comparison GPU allocation exceeds pre-load dedicated budget".into());
        }
        // The lowest *observed* free sample includes residency outside llama's
        // buffer accounting. Keep it separate from the exact buffer bound.
        // Never synthesize a sample by subtracting buffer sizes from free.
        let min_free_bytes = start.min(screen_allocated[i]).min(screen_executed[i])
            .min(receipt.free_allocated[i]).min(receipt.free_executed[i]);
        let observed = ObservedVram { start_free_bytes: start, min_free_bytes, reserve_bytes: 0 };
        if !observed.valid(actual_split[i]) {
            return Err("Retained comparison lacks observed VRAM pressure".into());
        }
        allocation_pci.push(pci);
        gpu_model_mib.push(mib(actual.model_bytes));
        allocated_gpu_mib_lower_bound.push(mib(lower));
        memory.push(observed);
    }

    Ok(Rate {
        context: receipt.context,
        split: actual_split,
        prefill_tps,
        decode_tps,
        samples: 1,
        sample_pairs: vec![BenchmarkSample {
            id: uuid::Uuid::new_v4().to_string(),
            prefill_tps,
            decode_tps,
            conditions: conditions.clone(),
        }],
        qualified: false,
        conditions: Some(conditions.clone()),
        memory,
        pipeline_parallelism: Some(receipt.pipeline),
        host_model_mib: Some(mib(receipt.host_model_bytes)),
        file_backed_model_bytes: receipt.file_backed_model_bytes,
        gpu_model_mib,
        allocation_pci,
        allocated_gpu_mib_lower_bound,
        load_mode: Some(candidate.mmap.clone()),
        host_required_bytes: Some(host_required),
    })
}

#[cfg(test)]
mod interactive_receipt_tests {
    use super::*;

    struct Fixture {
        receipt: Value,
        screen: ContextScreen,
        candidate: AdaptiveCandidate,
        plan: ContextBatchPlan,
        metadata: Vec<ContextMemoryRow>,
        free: Vec<u64>,
        host: Option<u64>,
        conditions: BenchmarkConditions,
    }

    impl Fixture {
        fn new() -> Self {
            let allocation = json!([
                {"name":"CUDA0","pci":"0000:01:00.0","modelBytes":400,"contextBytes":50,"computeBytes":50},
                {"name":"CUDA1","pci":"0000:02:00.0","modelBytes":300,"contextBytes":50,"computeBytes":50}
            ]);
            Self {
                receipt: json!({
                    "status":"measured","sampleId":1,"promptTokens":256,"generatedTokens":64,
                    "promptTokenIds":vec![12;256],"tokens":vec![13;64],
                    "initSeconds":0.3,"prefillSeconds":2.0,"decodeSeconds":4.0,"freeSeconds":0.05,
                    "context":2048,"slotContext":1024,
                    "cacheK":"f16","cacheV":"q8_0","unified":false,"requestedPipeline":null,
                    "pipeline":false,"effectiveBatch":512,"effectiveUbatch":256,
                    "actualSplit":{"total":3,"devices":{"CPU":0,"CUDA0":2,"CUDA1":1}},
                    "hostModelBytes":150,"hostAllocation":250,"allocation":allocation.clone(),
                    "freeBefore":[1600,1700],"freeAllocated":[1400,1500],"freeExecuted":[1300,1450],
                    "freeAfter":[1600,1700]
                }),
                screen: serde_json::from_value(json!({
                    "status":"screened","context":2048,"slotContext":1024,"cacheK":"f16","cacheV":"q8_0",
                    "unified":false,"pipeline":false,"effectiveBatch":512,"effectiveUbatch":256,
                    "hostAllocation":240,"allocation":allocation,"freeBefore":[1600,1700],
                    "freeAllocated":[1400,1500],"freeExecuted":[1350,1450],"freeAfter":[1600,1700],
                    "initSeconds":0.3,"prefillSeconds":0.4,"decodeSeconds":1.0,"freeSeconds":0.05,
                    "tokens":vec![13;16]
                })).unwrap(),
                candidate: AdaptiveCandidate {context:2048,split:vec![2,1],mmap:"mmap".into(),pipeline:None},
                plan: serde_json::from_value(json!({
                    "schema":5,"args":["--parallel","2","--batch-size","512","--ubatch-size","256",
                        "--load-mode","mmap","--n-gpu-layers","3","--tensor-split","2,1","--device","CUDA0,CUDA1"],
                    "candidates":[{"context":2048,"cacheK":"f16","cacheV":"q8_0","unified":false,"hostExtraBytes":0}],
                    "promptTokens":512,"probe":{"devices":[
                        {"name":"CUDA0","pci":"0000:01:00.0","dedicatedFree":2000},
                        {"name":"CUDA1","pci":"0000:02:00.0","dedicatedFree":2000}],
                        "interactive":{"historicalContexts":[],"promptTokens":256,"generatedTokens":64,
                            "workload":[1024,1024]}}
                })).unwrap(),
                metadata: [("Host",150),("CUDA1",300),("CUDA0",400)].into_iter().map(|(name,model)| {
                    ContextMemoryRow {name:name.into(),model,context:0,compute:0,file_backed_lookup_bytes:None,file_backed_model_bytes:None}
                }).collect(),
                free: vec![2000,2000],
                host: Some(300),
                conditions: BenchmarkConditions {shape:INTERACTIVE_SHAPE,before:BenchmarkEnvironment::default(),
                    observed_pool:vec![],after:Some(BenchmarkEnvironment::default())},
            }
        }

        fn rate(&self) -> Result<Rate, String> {
            retained_comparison_rate(&self.receipt,&self.screen,&self.candidate,&self.plan,&self.metadata,
                &self.free,self.host,&self.conditions)
        }
    }

    #[test]
    fn complete_comparison_preserves_paired_rates_and_observed_bounds() {
        let f = Fixture::new();
        let rate = f.rate().unwrap();
        assert_eq!((rate.prefill_tps, rate.decode_tps), (128., 16.));
        assert_eq!(rate.split, vec![2,1]);
        assert_eq!(rate.samples, 1);
        assert!(!rate.qualified);
        assert_eq!(rate.conditions.as_ref(), Some(&f.conditions));
        assert_eq!(rate.sample_pairs.len(), 1);
        assert_eq!(rate.sample_pairs[0].conditions, f.conditions);
        assert!(uuid::Uuid::parse_str(&rate.sample_pairs[0].id).is_ok());
        assert_ne!(rate.sample_pairs[0].id, f.rate().unwrap().sample_pairs[0].id);
        assert!(rate.has_allocation_proof(&rate.allocation_pci));
        assert_eq!(rate.memory[0].start_free_bytes, 2000);
        assert_eq!(rate.memory[0].min_free_bytes, 1300);
        assert_eq!(rate.allocated_gpu_mib_lower_bound[0], 500. / 1_048_576.);
        assert_eq!(rate.host_required_bytes, Some(250));
    }

    #[test]
    fn mapped_ordinary_model_does_not_consume_physical_host_budget() {
        let mut f=Fixture::new();
        let mapped=51_219_961_720u64;
        f.metadata.iter_mut().find(|r|r.name=="Host").unwrap().model=mapped+150;
        f.metadata.iter_mut().find(|r|r.name=="Host").unwrap().file_backed_model_bytes=Some(mapped);
        f.screen.file_backed_model_bytes=Some(mapped);
        f.receipt["hostModelBytes"]=json!(mapped+150);
        f.receipt["fileBackedModelBytes"]=json!(mapped);
        let rate=f.rate().unwrap();
        assert_eq!(rate.file_backed_model_bytes,Some(mapped));
        assert_eq!(rate.host_required_bytes,Some(250));
        f.host=Some(249);assert!(f.rate().is_err());
        f.host=Some(300);
        f.receipt["hostAllocation"]=json!(149);assert!(f.rate().is_err());
        f.receipt["hostAllocation"]=json!(250);
        f.screen.file_backed_model_bytes=None;assert!(f.rate().is_err());
        f.screen.file_backed_model_bytes=Some(mapped);
        f.receipt["fileBackedModelBytes"]=json!(mapped+151);assert!(f.rate().is_err());
        f.receipt["fileBackedModelBytes"]=json!(mapped);
        f.metadata.iter_mut().find(|r|r.name=="Host").unwrap().file_backed_model_bytes=None;
        assert!(f.rate().is_err());
    }

    #[test]
    fn file_backed_lookup_bytes_must_match_screen_and_metadata() {
        let mut f=Fixture::new();
        f.plan.args.extend(["--lazy-mode".into(),"hybrid".into(),"--lookup-cache-ram-mib".into(),"16".into()]);
        f.receipt["fileBackedLookupBytes"]=json!(14080315392u64);
        f.screen.file_backed_lookup_bytes=Some(14080315392);
        f.metadata.iter_mut().find(|r|r.name=="Host").unwrap().file_backed_lookup_bytes=Some(14080315392);
        assert!(f.rate().is_ok());
        f.receipt["fileBackedLookupBytes"]=json!(0);
        assert!(f.rate().is_err());
        f.receipt["fileBackedLookupBytes"]=json!(14080315392u64);
        f.screen.file_backed_lookup_bytes=Some(0);
        assert!(f.rate().is_err());
        f.screen.file_backed_lookup_bytes=Some(14080315392);
        f.metadata.iter_mut().find(|r|r.name=="Host").unwrap().file_backed_lookup_bytes=None;
        assert!(f.rate().is_err());
    }

    #[test]
    fn rejects_short_wrong_and_partial_workloads_but_accepts_slow_complete_sample() {
        for (key, wrong) in [
            ("status",json!("timeout")), ("promptTokens",json!(255)), ("generatedTokens",json!(16)),
            ("tokens",json!(vec![1;63])), ("tokens",json!(vec![-1;64])), ("tokens",json!(vec![i64::MAX;64])),
            ("prefillSeconds",json!(0.0)), ("decodeSeconds",Value::Null),
            ("prefillSeconds",json!(1e-310)), ("sampleId",json!(0)),
            ("promptTokenIds",json!(vec![1;255])), ("promptTokenIds",json!(vec![-1;256])),
        ] {
            let mut f = Fixture::new();
            f.receipt[key] = wrong;
            assert!(f.rate().is_err(), "accepted invalid {key}");
        }
        let mut f = Fixture::new();
        f.receipt["decodeSeconds"] = json!(60.0);
        assert!(f.rate().is_ok());
        f.conditions.after = None;
        assert!(f.rate().is_err());
        f.conditions.after = Some(BenchmarkEnvironment::default());
        f.conditions.shape = [1024,1024];
        assert!(f.rate().is_err());
    }

    #[test]
    fn rejects_different_geometry_or_speculative_surrogate() {
        for (key, wrong) in [
            ("context",json!(4096)), ("slotContext",json!(2048)), ("cacheK",json!("q8_0")),
            ("unified",json!(true)), ("requestedPipeline",json!(false)), ("pipeline",json!(true)),
            ("effectiveBatch",json!(128)), ("effectiveUbatch",json!(32)),
            ("actualSplit",json!({"total":3,"devices":{"CPU":0,"CUDA0":1,"CUDA1":2}})),
            ("projectorRetained",json!(true)),
        ] {
            let mut f = Fixture::new();
            f.receipt[key] = wrong;
            assert!(f.rate().is_err(), "accepted invalid {key}");
        }
        let mut f = Fixture::new();
        f.receipt.as_object_mut().unwrap().remove("requestedPipeline");
        assert!(f.rate().is_err());
        let mut f = Fixture::new();
        f.screen.status = "equivalent".into();
        assert!(f.rate().is_err());
        f.screen.status = "screened".into();
        f.plan.args.extend(["--spec-type".into(), "draft-mtp".into()]);
        assert!(f.rate().is_err());
    }

    #[test]
    fn validated_refined_context_can_supply_a_complete_comparison() {
        let mut f=Fixture::new();
        f.plan.probe.as_mut().unwrap().refine_alignment=Some(512);
        f.candidate.context=4096;
        f.candidate.pipeline=Some(false);
        f.screen.context=4096;
        f.screen.slot_context=Some(2048);
        f.screen.requested_pipeline=Some(false);
        f.receipt["context"]=json!(4096);
        f.receipt["slotContext"]=json!(2048);
        f.receipt["requestedPipeline"]=json!(false);
        assert!(f.rate().is_ok());
        f.plan.probe.as_mut().unwrap().refine_alignment=None;
        assert!(f.rate().is_err());
    }

    #[test]
    fn projector_must_be_the_same_retained_geometry() {
        let mut f = Fixture::new();
        let geometry = json!({"effectiveUbatch":256,"mixed":false,"noncausal":false,
            "minImageTokens":64,"maxImageTokens":128,"visionSize":1280,"visionProbeTokens":1024});
        f.plan.args.extend(["--mmproj".into(), "projector.gguf".into()]);
        f.screen.projector_retained = Some(false); // first screen loaded it
        f.screen.projector_geometry = Some(geometry.clone());
        assert!(f.rate().is_err());
        f.receipt["projectorRetained"] = json!(true);
        f.receipt["projectorGeometry"] = geometry;
        assert!(f.rate().is_err());
        f.receipt["projectorHostBytes"] = json!(25);
        f.screen.projector_host_bytes=Some(25);
        assert!(f.rate().is_err(),"missing GPU projector byte proof");
        f.receipt["allocation"][0]["projectorBytes"]=json!(100);
        f.receipt["allocation"][1]["projectorBytes"]=json!(0);
        f.screen.allocation.as_mut().unwrap()[0].projector_bytes=Some(100);
        f.screen.allocation.as_mut().unwrap()[1].projector_bytes=Some(0);
        let rate=f.rate().unwrap();
        assert_eq!(rate.host_required_bytes,Some(250));
        assert_eq!(rate.allocated_gpu_mib_lower_bound[0],600./1_048_576.);
        assert_eq!(rate.gpu_model_mib[0],400./1_048_576.);
        // A matching projector recreated due to intervening context geometry
        // is also legitimate; it has real allocation evidence.
        f.receipt["projectorRetained"]=json!(false);
        assert!(f.rate().is_ok());
        f.receipt["allocation"][0]["projectorBytes"]=json!(4u64*1024*1024*1024);
        assert!(f.rate().is_err(),"projector bytes must count against dedicated budget");
        f.receipt["allocation"][0]["projectorBytes"]=json!(100);
        f.receipt["projectorGeometry"]["mixed"] = json!(true);
        assert!(f.rate().is_err());
    }

    #[test]
    fn rejects_missing_or_reordered_post_inference_pci_even_with_a_valid_screen() {
        let mut f = Fixture::new();
        let allocation = f.receipt["allocation"].clone();
        f.receipt.as_object_mut().unwrap().remove("allocation");
        assert!(f.rate().is_err());
        f.receipt["allocation"] = allocation.clone();
        f.receipt["allocation"].as_array_mut().unwrap().swap(0,1);
        assert!(f.rate().is_err());
        f.receipt["allocation"] = allocation;
        f.receipt["allocation"][1]["pci"] = json!("0000:01:00.0");
        assert!(f.rate().is_err());
        f.receipt["allocation"][1]["pci"] = json!("invalid");
        assert!(f.rate().is_err());
    }

    #[test]
    fn rejects_unproven_or_unaffordable_gpu_and_host_memory() {
        for (key, wrong) in [
            ("hostAllocation",json!(149)), ("hostAllocation",json!(301)),
            ("hostModelBytes",json!(151)), ("freeAllocated",json!([1400])),
            ("freeExecuted",Value::Null),
        ] {
            let mut f = Fixture::new();
            f.receipt[key] = wrong;
            assert!(f.rate().is_err(), "accepted invalid {key}");
        }
        let mut f = Fixture::new();
        f.receipt["allocation"][0]["modelBytes"] = json!(401);
        assert!(f.rate().is_err());
        f.receipt["allocation"][0]["modelBytes"] = json!(400);
        f.receipt["allocation"][0]["computeBytes"] = json!(u64::MAX);
        assert!(f.rate().is_err());
        f.receipt["allocation"][0]["computeBytes"] = json!(1_048_576+1600);
        assert!(f.rate().is_err());
        f.receipt["allocation"][0]["computeBytes"] = json!(50);
        f.host = None;
        assert!(f.rate().is_err());
        f.host = Some(300);
        f.metadata.push(f.metadata[0].clone());
        assert!(f.rate().is_err());
    }
}

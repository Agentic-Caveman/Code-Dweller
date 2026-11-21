#!/usr/bin/env bun
// Opt-in llama.cpp async-CPU comparison using identical partial-offload
// inference workloads. Never installs or replaces the active app runtime.
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { setTimeout as pause } from "node:timers/promises";

const params = Object.fromEntries(process.argv.slice(2).flatMap((a, i, arr) =>
  a.startsWith("--") && arr[i + 1] && !arr[i + 1].startsWith("--") ? [[a, arr[i + 1]]] : []));
const exe = resolve(params["--exe"] ?? "E:/experimental_data_root/llama070/build-cd/bin/llama-server.exe");
const model = resolve(params["--model"] ?? "E:/AI/models/mradermacher/Huihui-Ornith-1.5-9B-abliterated-i1-GGUF/Huihui-Ornith-1.5-9B-abliterated.i1-Q6_K.gguf");
const out = resolve(params["--output"] ?? "E:/experimental_data_root/llama070/build-cd/async-cpu-bench");
const runs = Math.min(10, Math.max(2, Number(params["--runs"] ?? 3)));
const gpuLayers = Number(params["--gpu-layers"] ?? 14);
const cpuMoeLayers = Number(params["--n-cpu-moe"] ?? 0);
const moeCacheMib = Number(params["--moe-cache-mib"] ?? 0);
const promptRecords = Number(params["--prompt-records"] ?? 30);
const maxTokens = Number(params["--max-tokens"] ?? 48);
const port = Number(params["--port"] ?? 50271);
if (!existsSync(exe) || !existsSync(model)) throw new Error("Missing executable or GGUF");
if (!Number.isInteger(runs) || !Number.isInteger(gpuLayers) ||
    !Number.isInteger(cpuMoeLayers) || cpuMoeLayers < 0 ||
    !Number.isInteger(moeCacheMib) || moeCacheMib < 0 ||
    !Number.isInteger(promptRecords) || promptRecords < 1 ||
    !Number.isInteger(maxTokens) || maxTokens < 1 ||
    !Number.isInteger(port) ||
    port < 1024 || port > 65534) throw new Error("Invalid benchmark options");
mkdirSync(out, { recursive: true });

async function ready(origin, child) {
  for (let i = 0; i < 180; i++) {
    if (child.exitCode !== null) throw new Error(`server exited early (${child.exitCode})`);
    try {
      const response = await fetch(origin + "/health", { signal: AbortSignal.timeout(1000) });
      if (response.ok && (await response.json()).status === "ok") return;
    } catch { /* Still loading; recheck or fail after deadline. */ }
    await pause(1000);
  }
  throw new Error("Timed out waiting for local model load");
}

function input(seed) {
  const context = Array.from({ length: promptRecords }, (_, n) =>
    `Record ${n + 1}: The CPU holds some model layers in host memory. The GPU executes the remaining layers. `).join("");
  return [
    { role: "system", content: "Answer accurately in one short paragraph." },
    { role: "user", content: `${context}\nRequest ${seed}: Explain which operations can overlap and why an input dependency requires synchronization.` },
  ];
}

async function sample(origin, seed) {
  const started = performance.now();
  const response = await fetch(origin + "/v1/chat/completions", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ model: "local", messages: input(seed), stream: false, temperature: 0, max_tokens: maxTokens }),
    signal: AbortSignal.timeout(180000),
  });
  const body = await response.json();
  if (!response.ok) throw new Error(`HTTP ${response.status}: ${JSON.stringify(body).slice(0,300)}`);
  const message = body.choices?.[0]?.message;
  // Reasoning-capable models may legitimately use the complete short decode
  // budget in reasoning_content before they produce visible final content.
  // Either populated channel verifies that inference generated real tokens.
  const content = message?.content || message?.reasoning_content;
  if (typeof content !== "string" || !content.length) throw new Error("No inference content in successful response");
  return {
    seconds: (performance.now() - started) / 1000,
    promptTokens: body.usage?.prompt_tokens,
    completionTokens: body.usage?.completion_tokens,
    content,
  };
}

const results = [];
for (const enabled of [false, true]) {
  const origin = `http://127.0.0.1:${port + Number(enabled)}`;
  // Do not interfere with any pre-existing server on the chosen port.
  try {
    await fetch(origin + "/health", { signal: AbortSignal.timeout(500) });
    throw new Error(`Benchmark port already occupied: ${origin}`);
  } catch (error) {
    if (String(error).includes("already occupied")) throw error;
  }
  const args = [
    "-m", model, "--host", "127.0.0.1", "--port", String(port + Number(enabled)),
    "-ngl", String(gpuLayers), "--split-mode", "none",
    ...(cpuMoeLayers > 0 ? ["--n-cpu-moe", String(cpuMoeLayers)] : []),
    "-c", "4096", "-b", "512", "-ub", "256", "-t", "8", "-tb", "8",
    "--no-cache-prompt", "--no-warmup", "--parallel", "1",
    ...(moeCacheMib > 0 ? ["--moe-cache-mib", String(moeCacheMib)] : []),
    ...(enabled ? ["--sched-async-cpu"] : []),
  ];
  const child = spawn(exe, args, { cwd: dirname(exe), windowsHide: true, stdio: ["ignore", "pipe", "pipe"] });
  let log = "";
  child.stdout.on("data", (bytes) => { log += bytes; });
  child.stderr.on("data", (bytes) => { log += bytes; });
  const mode = enabled ? "on" : "off";
  try {
    await ready(origin, child);
    await sample(origin, "warmup");
    const samples = [];
    for (let i = 0; i < runs; i++) {
      const result = await sample(origin, `comparison-${i}`);
      samples.push(result);
      process.stdout.write(`${mode} request ${i + 1}/${runs}: ${result.seconds.toFixed(3)} s; ${result.promptTokens} prompt / ${result.completionTokens} completion tokens\n`);
    }
    const times = samples.map((r) => r.seconds).sort((a, b) => a - b);
    const middle = Math.floor(times.length / 2);
    const median = times.length % 2 === 0
      ? (times[middle - 1] + times[middle]) / 2
      : times[middle];
    results.push({ mode, enabled, gpuLayers, cpuMoeLayers, moeCacheMib, medianSeconds: median, samples });
  } finally {
    if (child.exitCode === null) {
      child.kill();
      await Promise.race([new Promise((done) => child.once("exit", done)), pause(15000)]);
    }
    writeFileSync(join(out, `${mode}.log`), log);
  }
}
if (results.length === 2) {
  const off = results[0].samples;
  const on = results[1].samples;
  for (let i = 0; i < runs; i++) {
    if (off[i].promptTokens !== on[i].promptTokens) {
      throw new Error(`Prompt token counts differ in matched request ${i}`);
    }
  }
}
const ratio = results[0].medianSeconds / results[1].medianSeconds;
const report = { testedAt: new Date().toISOString(), source: exe, model, gpuLayers, cpuMoeLayers, moeCacheMib, promptRecords, maxTokens, runs, speedupFactor: ratio, results };
writeFileSync(join(out, "result.json"), JSON.stringify(report, null, 2));
process.stdout.write(`Median latency ratio (off/on): ${ratio.toFixed(3)}x\nReport: ${join(out, "result.json")}\n`);

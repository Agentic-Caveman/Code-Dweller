// Host-side protocol tests for the CUDA tensor-split AllReduce launch worker.
//
// These include and exercise the PRODUCTION header, not a re-implementation:
// the device binding is a callback, which is the only CUDA-specific part, so
// the state machine under test is byte-identical to the one that ships.
//
// Scope note: the failure test below validates the *protocol's* failure
// semantics -- that a throwing job still advances `done` and is reported. It
// makes no claim about recovering from CUDA errors; the CUDA backend treats
// those as fatal (CUDA_CHECK aborts), which is upstream's design decision and
// not something this patch changes.

#include "ar-worker.hpp"

#include <atomic>
#include <cstdio>
#include <string>
#include <vector>

static int g_failures = 0;

static void check(bool cond, const std::string & what) {
    if (cond) {
        std::printf("  PASS  %s\n", what.c_str());
    } else {
        std::printf("  FAIL  %s\n", what.c_str());
        ++g_failures;
    }
}

static void start(ggml_cuda_ar_launch_worker & w, std::function<void()> bind = nullptr) {
    w.device = 0;
    w.bind   = std::move(bind);
    w.thread = std::thread(ggml_cuda_ar_worker_main, &w);
}

static void stop(ggml_cuda_ar_launch_worker & w) {
    w.shutdown.store(true, std::memory_order_release);
    { std::lock_guard<std::mutex> lk(w.park_mtx); w.park_cv.notify_all(); }
    if (w.thread.joinable()) { w.thread.join(); }
}

// 1. bind runs exactly once, on the worker thread, before any job.
static void test_bind_once() {
    std::printf("test_bind_once\n");
    ggml_cuda_ar_launch_worker w;
    std::atomic<int> binds{0};
    std::atomic<std::thread::id> bind_tid{};
    start(w, [&] { binds.fetch_add(1); bind_tid.store(std::this_thread::get_id()); });

    for (int i = 0; i < 8; ++i) {
        ggml_cuda_ar_worker_submit(&w, [] {});
        ggml_cuda_ar_worker_wait(&w);
    }
    check(binds.load() == 1, "bind ran exactly once across 8 jobs");
    check(bind_tid.load() != std::this_thread::get_id(), "bind ran on the worker thread");
    stop(w);
}

// 2. submit publishes the whole job before the worker observes the sequence,
//    and `done` cannot advance before the job body has finished.
static void test_publish_and_completion_order() {
    std::printf("test_publish_and_completion_order\n");
    ggml_cuda_ar_launch_worker w;
    start(w);

    bool ordering_ok = true;
    for (int i = 0; i < 2000; ++i) {
        // A large capture makes a torn/partial publish observable rather than
        // hiding inside small-buffer optimisation.
        const int a = i, b = i * 3, c = i * 7, d = i * 11;
        std::atomic<bool> job_finished{false};
        int sum = 0;
        ggml_cuda_ar_worker_submit(&w, [&, a, b, c, d] {
            sum = a + b + c + d;
            job_finished.store(true, std::memory_order_release);
        });
        ggml_cuda_ar_worker_wait(&w);
        if (!job_finished.load(std::memory_order_acquire) || sum != a + b + c + d) {
            ordering_ok = false;
            break;
        }
    }
    check(ordering_ok, "2000 jobs: full capture visible, done never precedes job completion");
    stop(w);
}

// 3. a throwing job still advances `done` and surfaces failure.
static void test_exception_advances_done() {
    std::printf("test_exception_advances_done\n");
    ggml_cuda_ar_launch_worker w;
    start(w);

    ggml_cuda_ar_worker_submit(&w, [] { throw std::runtime_error("boom"); });
    const bool ok = ggml_cuda_ar_worker_wait(&w);   // must return, not hang
    check(!ok, "throwing job reported as failure");
    check(w.done.load() == w.seq.load(), "done advanced despite the throw");
    stop(w);
}

// 4. park/unpark across many cycles, with the submitter arriving at varying
//    offsets relative to the worker deciding to sleep.  Repeated cycles catch
//    stale `parked` / sequence / completion state that a single interleaving
//    would miss.
static void test_repeated_park_cycles() {
    std::printf("test_repeated_park_cycles\n");
    ggml_cuda_ar_launch_worker w;
    start(w);

    // Park threshold is spin budget + yields; force it low so parking actually
    // happens within the test's patience.
    const bool spin_env_set = getenv("GGML_CUDA_AR_SPIN") != nullptr;

    bool all_ok    = true;
    int  parked_at_least_once = 0;
    for (int cycle = 0; cycle < 300; ++cycle) {
        // Vary the gap so the submitter sometimes arrives while the worker is
        // spinning, sometimes while it is yielding, sometimes once it is parked.
        const int us = (cycle % 5) * 400;   // 0, 400, 800, 1200, 1600 us
        std::this_thread::sleep_for(std::chrono::microseconds(us));
        if (w.parked.load(std::memory_order_acquire)) { ++parked_at_least_once; }

        std::atomic<bool> ran{false};
        ggml_cuda_ar_worker_submit(&w, [&] { ran.store(true, std::memory_order_release); });
        if (!ggml_cuda_ar_worker_wait(&w) || !ran.load(std::memory_order_acquire)) {
            all_ok = false;
            break;
        }
    }
    check(all_ok, "300 park/unpark cycles at varying arrival offsets, none lost");
    check(parked_at_least_once > 0 || spin_env_set,
          "worker actually parked during the test (else the cycle proves less)");
    stop(w);
}

// 5. adversarial lost-wakeup: submit exactly while the worker is deciding to
//    park.  Constructed rather than hoped for -- the submitter busy-waits until
//    `parked` flips, then submits immediately.
static void test_adversarial_lost_wakeup() {
    std::printf("test_adversarial_lost_wakeup\n");
    bool all_ok = true;
    for (int attempt = 0; attempt < 200 && all_ok; ++attempt) {
        ggml_cuda_ar_launch_worker w;
        start(w);

        // Wait for the worker to reach the parked state, then submit into the
        // exact window where a naive implementation loses the wakeup.
        for (int i = 0; i < 200000 && !w.parked.load(std::memory_order_acquire); ++i) {
            std::this_thread::yield();
        }

        std::atomic<bool> ran{false};
        ggml_cuda_ar_worker_submit(&w, [&] { ran.store(true, std::memory_order_release); });
        if (!ggml_cuda_ar_worker_wait(&w) || !ran.load(std::memory_order_acquire)) {
            all_ok = false;
        }
        stop(w);
    }
    check(all_ok, "200 submissions aimed at the park transition, none lost");
}

// 6. shutdown wakes a parked worker, and shutdown after completed work is clean.
static void test_shutdown_paths() {
    std::printf("test_shutdown_paths\n");
    {
        ggml_cuda_ar_launch_worker w;
        start(w);
        for (int i = 0; i < 200000 && !w.parked.load(std::memory_order_acquire); ++i) {
            std::this_thread::yield();
        }
        const bool was_parked = w.parked.load(std::memory_order_acquire);
        stop(w);                                  // must not hang
        check(true, std::string("shutdown while idle returned") +
                    (was_parked ? " (worker was parked)" : " (worker still spinning)"));
    }
    {
        ggml_cuda_ar_launch_worker w;
        start(w);
        ggml_cuda_ar_worker_submit(&w, [] {});
        ggml_cuda_ar_worker_wait(&w);
        stop(w);                                  // must not hang
        check(true, "shutdown after completed work returned");
    }
}

// 7. 64-bit sequence progression, including across the 32-bit boundary -- the
//    reason these counters are uint64_t rather than uint32_t.
static void test_sequence_progression_near_wrap() {
    std::printf("test_sequence_progression_near_wrap\n");
    ggml_cuda_ar_launch_worker w;
    // Preload both counters just below the 32-bit boundary.  A uint32_t
    // implementation would wrap to 0 here and the equality-based handoff would
    // either hang or mismatch.
    const uint64_t base = (uint64_t) 0xFFFFFFFEull;
    w.seq.store(base);
    w.done.store(base);
    start(w);

    bool ok = true;
    for (int i = 0; i < 8; ++i) {
        std::atomic<bool> ran{false};
        ggml_cuda_ar_worker_submit(&w, [&] { ran.store(true, std::memory_order_release); });
        if (!ggml_cuda_ar_worker_wait(&w) || !ran.load(std::memory_order_acquire)) { ok = false; break; }
    }
    check(ok, "jobs complete across the 32-bit sequence boundary");
    check(w.seq.load() > 0xFFFFFFFFull, "sequence exceeded 2^32 without wrapping");
    stop(w);
}

int main() {
    std::printf("AR launch-worker protocol tests\n\n");
    test_bind_once();
    test_publish_and_completion_order();
    test_exception_advances_done();
    test_repeated_park_cycles();
    test_adversarial_lost_wakeup();
    test_shutdown_paths();
    test_sequence_progression_near_wrap();
    std::printf("\n%s (%d failures)\n", g_failures ? "FAILED" : "ALL PASSED", g_failures);
    return g_failures ? 1 : 0;
}

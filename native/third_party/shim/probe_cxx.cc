// For the tests only (dfv_engine/tests/cxx_probe.rs), PHASE5_DESIGN 3.3: C++
// exceptions in a static library linked into a Rust program by WinLibs' gcc.
// They have to unwind and be caught inside the C++ code on any thread. libjxl
// itself catches nothing (0.13.0 has no `catch`): without memory it throws
// through its C functions, so jxl_shim.cc catches at that border, as
// dfv_probe_cxx_guarded does here. An exception that reaches a Rust frame
// ends the program.
#ifdef __x86_64__
#include <immintrin.h>
#ifndef _WIN32
#include <cpuid.h>
#endif
#endif

#include <atomic>
#include <cstdint>
#include <exception>
#include <stdexcept>
#include <string>
#include <thread>
#include <vector>

namespace {

std::atomic<int> alive{0};

// Counts itself, so that a frame skipped by a bad unwind shows.
struct Counted {
  Counted() { alive++; }
  ~Counted() { alive--; }
};

struct Failure : std::runtime_error {
  int depth;
  Failure(const std::string& what, int d) : std::runtime_error(what), depth(d) {}
};

__attribute__((noinline)) int down(int n, int seed) {
  Counted here;
  std::vector<int> some(static_cast<size_t>(n) + 1, seed);
  if (n == 0) throw Failure("bottom " + std::to_string(seed), seed);
  return down(n - 1, seed) + some[0];
}

int round_trip(int seed) {
  try {
    return -down(8 + seed % 5, seed);
  } catch (const Failure& e) {
    return e.depth == seed && e.what() == "bottom " + std::to_string(seed) ? 1 : 0;
  } catch (...) {
    return 0;
  }
}

}  // namespace

// Throw and catch `rounds` times on the calling thread; how many went right.
extern "C" int dfv_probe_cxx_catch(int rounds) {
  int ok = 0;
  for (int i = 0; i < rounds; i++) ok += round_trip(i);
  return alive == 0 ? ok : -1;
}

// The same on `threads` C++ threads at once, each of which also hands an
// exception to this thread, where it is thrown again and caught.
extern "C" int dfv_probe_cxx_threads(int threads, int rounds) {
  std::vector<std::thread> pool;
  std::vector<int> ok(static_cast<size_t>(threads));
  std::vector<std::exception_ptr> handed(static_cast<size_t>(threads));
  for (int t = 0; t < threads; t++) {
    pool.emplace_back([&, t] {
      for (int i = 0; i < rounds; i++) ok[t] += round_trip(t * 1000 + i);
      try {
        down(3, t);
      } catch (...) {
        handed[t] = std::current_exception();
      }
    });
  }
  for (auto& t : pool) t.join();
  int total = 0;
  for (int t = 0; t < threads; t++) {
    total += ok[t];
    try {
      std::rethrow_exception(handed[t]);
    } catch (const Failure& e) {
      total += e.depth == t;
    }
  }
  return total;
}

// A function that Rust calls may never let an exception out. This is the
// `catch (...)` at the border, as in jxl_shim.cc, the one place that has it:
// no library here catches by itself.
extern "C" int dfv_probe_cxx_guarded(int fail) {
  try {
    if (fail) throw 7;
    return 0;
  } catch (...) {
    return -1;
  }
}

// GCC bug 54412: a 32-byte vector passed by value is put on a stack that
// Windows aligns to 16 bytes only. build_deps.py's assembler option makes
// these moves unaligned; without it this crashes on about every second
// stack position. `shift` moves the stack by 16 bytes at a time. -1: this CPU
// has no AVX2.
#ifdef __x86_64__
static bool has_avx2() {
#ifdef _WIN32
  return __builtin_cpu_supports("avx2");
#else
  // GCC's and clang's own test needs a part of their run-time libraries that
  // Rust does not link.
  unsigned a, b, c, d, low, high;
  if (!__get_cpuid(1, &a, &b, &c, &d) || !(c & bit_OSXSAVE)) return false;
  __asm__("xgetbv" : "=a"(low), "=d"(high) : "c"(0));
  return (low & 6) == 6 && __get_cpuid_count(7, 0, &a, &b, &c, &d) && (b & bit_AVX2);
#endif
}

__attribute__((noinline, target("avx2"))) static __m256i add(__m256i* to, __m256i by, float) {
  to[1] = _mm256_add_epi8(to[1], by);
  return to[1];
}

__attribute__((noinline, target("avx2"))) static __m256i by_value(const uint8_t* p, int n) {
  __m256i held[4];
  for (int i = 0; i < 4; i++) held[i] = _mm256_loadu_si256(reinterpret_cast<const __m256i*>(p + 32 * i));
  __m256i a = held[0], b = held[1];
  for (int i = 0; i < n; i++) {
    a = _mm256_add_epi8(a, add(held, b, 1.0f));
    b = _mm256_xor_si256(b, a);
  }
  return _mm256_add_epi8(a, b);
}

extern "C" int dfv_probe_cxx_vectors(int shift) {
  if (!has_avx2()) return -1;
  volatile char* moved = static_cast<volatile char*>(__builtin_alloca(16 * static_cast<size_t>(shift) + 16));
  moved[0] = 0;
  uint8_t in[128], out[32];
  for (int i = 0; i < 128; i++) in[i] = static_cast<uint8_t>(i * 7);
  struct Run {
    __attribute__((noinline, target("avx2"))) static void go(uint8_t* o, const uint8_t* p) {
      _mm256_storeu_si256(reinterpret_cast<__m256i*>(o), by_value(p, 3));
    }
  };
  Run::go(out, in);
  uint32_t sum = moved[0];
  for (int i = 0; i < 32; i++) sum = sum * 31 + out[i];
  return static_cast<int>(sum & 0x7fffffff);
}
#else
extern "C" int dfv_probe_cxx_vectors(int) { return -1; }
#endif

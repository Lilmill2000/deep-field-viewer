// For the tests only (dfv_engine/tests/clib.rs): memory that runs out when a
// test says so, on every system. macOS has no limit for a process that its
// malloc keeps to, so without this nothing inside libjxl would ever have
// thrown there. A JxlMemoryManager takes its blocks here, and jxl_shim.cc's
// `operator new` once it is told to (dfv_jxl_test_memory): one count for both.
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstdlib>

#if defined(__APPLE__)
#include <malloc/malloc.h>
#define SIZE_OF(p) malloc_size(p)
#elif defined(_WIN32)
#include <malloc.h>
#define SIZE_OF(p) _msize(p)
#else
#include <malloc.h>
#define SIZE_OF(p) malloc_usable_size(p)
#endif

namespace {
std::atomic<int64_t> left{INT64_MAX};  // requests still granted
std::atomic<int64_t> held{0};          // bytes not given back
}  // namespace

// As JxlMemoryManager's `alloc` and `free`, and as dfv_jxl_test_memory takes
// them; the first argument is not used.
extern "C" void* dfv_probe_take(void*, size_t size) {
  if (left.fetch_sub(1) <= 0) return nullptr;
  void* p = std::malloc(size ? size : 1);
  if (p) held += static_cast<int64_t>(SIZE_OF(p));
  return p;
}
extern "C" void dfv_probe_give(void*, void* p) {
  if (!p) return;
  held -= static_cast<int64_t>(SIZE_OF(p));
  std::free(p);
}

// Grant `n` requests from now on, then none; how many were left before.
extern "C" int64_t dfv_probe_grant(int64_t n) { return left.exchange(n); }
extern "C" int64_t dfv_probe_held() { return held; }

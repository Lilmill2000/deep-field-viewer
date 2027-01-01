// libjxl's C functions for Rust, with C++ exceptions stopped at the border
// (dfv_engine/src/clib/jxl.rs, PHASE5_DESIGN 3.3). libjxl 0.13.0 has no
// `catch` of its own: without memory its std::vector and `new` throw
// std::bad_alloc straight through its C functions, and an exception that
// reaches a Rust frame ends the program. Here it becomes the function's own
// error.
//
// The rule for whoever needs another function: every one that takes a coder
// or its settings and answers with a status or a pointer goes through
// DFV_GUARD below and is bound by its dfv_ name. Bound as they are, because
// they cannot throw: the versions, the Destroy and CloseInput functions, and
// those that fill in a struct (bench/tests/test_deps.py holds the list).
//
// After an error, whichever kind, the coder is only good for destroying.
//
// Catching is not enough by itself: a throw needs memory too, for the stack it
// unwinds on and for the runtime's record of the thread, and where there is
// none the program ends after all. So nobody waits for the last byte: the C++
// side's own memory (`operator new`, below) is refused while there is some
// left, as the engine's memory manager does with the buffers.
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstdlib>
#include <new>

#include "jxl/decode.h"
#include "jxl/encode.h"
#include "jxl/parallel_runner.h"

namespace {
std::atomic<uint32_t> caught{0};
}  // namespace

// How many exceptions were stopped here so far, in the whole process.
extern "C" uint32_t dfv_jxl_caught() { return caught; }

// ---- memory that runs out --------------------------------------------------

namespace {
// Whether so many more bytes may be taken; null: always.
std::atomic<bool (*)(size_t)> has_room{nullptr};
// Smaller things are not asked about.
constexpr size_t kAskFrom = 4096;
}  // namespace

extern "C" void dfv_jxl_set_room(bool (*room)(size_t)) { has_room = room; }

// For the tests alone (tests/clib.rs): all of the C++ side's memory comes from
// `take` and goes back to `give`, which count and refuse. Theirs is malloc's
// too, so it doesn't matter who gave a block that comes back. There can be only
// one `operator new` in a program, so the tests can't bring their own.
namespace {
std::atomic<void* (*)(void*, size_t)> test_take{nullptr};
std::atomic<void (*)(void*, void*)> test_give{nullptr};
}  // namespace

extern "C" void dfv_jxl_test_memory(void* (*take)(void*, size_t), void (*give)(void*, void*)) {
  test_give = give;
  test_take = take;
}

// The program's `operator new` (libstdc++ and libc++ let a program bring its
// own, and their `new[]` and nothrow ones go through it). All its C++ is
// libjxl and highway.
void* operator new(size_t size) {
  if (const auto take = test_take.load(std::memory_order_relaxed)) {
    if (void* p = take(nullptr, size)) return p;
    throw std::bad_alloc();
  }
  if (size >= kAskFrom) {
    const auto room = has_room.load(std::memory_order_relaxed);
    if (room && !room(size)) throw std::bad_alloc();
  }
  void* p = std::malloc(size ? size : 1);
  if (!p) throw std::bad_alloc();
  return p;
}
void operator delete(void* p) noexcept {
  if (const auto give = test_give.load(std::memory_order_relaxed)) return give(nullptr, p);
  std::free(p);
}
void operator delete(void* p, size_t) noexcept { operator delete(p); }

namespace __cxxabiv1 {
extern "C" void* __cxa_get_globals() noexcept;
}

// Take what a throw needs on this thread, while there is memory: a piece of
// the stack below the caller, and the runtime's record of the thread.
extern "C" __attribute__((noinline)) void dfv_jxl_ready() {
  volatile char room[128 << 10];
  for (size_t i = 0; i < sizeof(room); i += 4096) room[i] = 1;
  __cxxabiv1::__cxa_get_globals();
}

// Return `call`, or `failed` for an exception.
#define DFV_TRY(failed, call) \
  try {                       \
    return call;              \
  } catch (...) {             \
    caught++;                 \
    return failed;            \
  }

// `name` as dfv_`name`, guarded.
#define DFV_GUARD(type, name, failed, params, args) \
  extern "C" type dfv_##name params { DFV_TRY(failed, name args) }

// ---- work on several threads ----------------------------------------------

// A caller's runner and its data (`jxl::Runner`). It stays the caller's, and
// must live as long as the coder it was given to.
struct DfvJxlRunner {
  JxlParallelRunner run;
  void* user;
};

namespace {

// One parallel step. libjxl's own functions run on the caller's threads, that
// is inside Rust frames, so what they throw is stopped here too.
struct Step {
  void* opaque;
  JxlParallelRunInit init;
  JxlParallelRunFunction run;
  std::atomic<bool> failed{false};
};

JxlParallelRetCode guarded_init(void* opaque, size_t threads) {
  Step* step = static_cast<Step*>(opaque);
  try {
    return step->init(step->opaque, threads);
  } catch (...) {
    caught++;
    step->failed = true;
    return JXL_PARALLEL_RET_RUNNER_ERROR;
  }
}

// After a failure the values that are left do nothing.
void guarded_run(void* opaque, uint32_t value, size_t thread) {
  Step* step = static_cast<Step*>(opaque);
  if (step->failed) return;
  try {
    step->run(step->opaque, value, thread);
  } catch (...) {
    caught++;
    step->failed = true;
  }
}

}  // namespace

// The runner libjxl gets: the caller's, with the work guarded. libjxl takes
// any answer but success as an error of the step.
extern "C" JxlParallelRetCode dfv_jxl_run(void* user, void* opaque, JxlParallelRunInit init, JxlParallelRunFunction run,
                                          uint32_t start, uint32_t end) {
  const DfvJxlRunner* own = static_cast<const DfvJxlRunner*>(user);
  Step step{opaque, init, run};
  const JxlParallelRetCode got = own->run(own->user, &step, guarded_init, guarded_run, start, end);
  return step.failed ? JXL_PARALLEL_RET_RUNNER_ERROR : got;
}

// Null: everything on the calling thread.
extern "C" JxlDecoderStatus dfv_JxlDecoderSetParallelRunner(JxlDecoder* dec, const DfvJxlRunner* runner) {
  DFV_TRY(JXL_DEC_ERROR, JxlDecoderSetParallelRunner(dec, runner ? dfv_jxl_run : nullptr, const_cast<DfvJxlRunner*>(runner)))
}
extern "C" JxlEncoderStatus dfv_JxlEncoderSetParallelRunner(JxlEncoder* enc, const DfvJxlRunner* runner) {
  DFV_TRY(JXL_ENC_ERROR, JxlEncoderSetParallelRunner(enc, runner ? dfv_jxl_run : nullptr, const_cast<DfvJxlRunner*>(runner)))
}

// ---- the decoder ----------------------------------------------------------

DFV_GUARD(JxlDecoder*, JxlDecoderCreate, nullptr, (const JxlMemoryManager* memory), (memory))
DFV_GUARD(JxlDecoderStatus, JxlDecoderSubscribeEvents, JXL_DEC_ERROR, (JxlDecoder* dec, int events), (dec, events))
DFV_GUARD(JxlDecoderStatus, JxlDecoderSetInput, JXL_DEC_ERROR, (JxlDecoder* dec, const uint8_t* data, size_t size),
          (dec, data, size))
DFV_GUARD(JxlDecoderStatus, JxlDecoderProcessInput, JXL_DEC_ERROR, (JxlDecoder* dec), (dec))
DFV_GUARD(JxlDecoderStatus, JxlDecoderGetBasicInfo, JXL_DEC_ERROR, (const JxlDecoder* dec, JxlBasicInfo* info), (dec, info))
DFV_GUARD(JxlDecoderStatus, JxlDecoderSetImageOutBuffer, JXL_DEC_ERROR,
          (JxlDecoder* dec, const JxlPixelFormat* format, void* buffer, size_t size), (dec, format, buffer, size))
DFV_GUARD(JxlDecoderStatus, JxlDecoderSetMultithreadedImageOutCallback, JXL_DEC_ERROR,
          (JxlDecoder* dec, const JxlPixelFormat* format, JxlImageOutInitCallback init, JxlImageOutRunCallback run,
           JxlImageOutDestroyCallback destroy, void* user),
          (dec, format, init, run, destroy, user))
DFV_GUARD(JxlDecoderStatus, JxlDecoderSetImageOutBitDepth, JXL_DEC_ERROR, (JxlDecoder* dec, const JxlBitDepth* depth),
          (dec, depth))
DFV_GUARD(JxlDecoderStatus, JxlDecoderSetUnpremultiplyAlpha, JXL_DEC_ERROR, (JxlDecoder* dec, JXL_BOOL unpremultiply),
          (dec, unpremultiply))
DFV_GUARD(JxlDecoderStatus, JxlDecoderSetKeepOrientation, JXL_DEC_ERROR, (JxlDecoder* dec, JXL_BOOL keep), (dec, keep))
DFV_GUARD(JxlDecoderStatus, JxlDecoderGetExtraChannelInfo, JXL_DEC_ERROR,
          (const JxlDecoder* dec, size_t index, JxlExtraChannelInfo* info), (dec, index, info))
DFV_GUARD(JxlDecoderStatus, JxlDecoderGetColorAsEncodedProfile, JXL_DEC_ERROR,
          (const JxlDecoder* dec, JxlColorProfileTarget target, JxlColorEncoding* color), (dec, target, color))
DFV_GUARD(JxlDecoderStatus, JxlDecoderGetICCProfileSize, JXL_DEC_ERROR,
          (const JxlDecoder* dec, JxlColorProfileTarget target, size_t* size), (dec, target, size))
DFV_GUARD(JxlDecoderStatus, JxlDecoderGetColorAsICCProfile, JXL_DEC_ERROR,
          (const JxlDecoder* dec, JxlColorProfileTarget target, uint8_t* icc, size_t size), (dec, target, icc, size))
DFV_GUARD(JxlDecoderStatus, JxlDecoderSetPreferredColorProfile, JXL_DEC_ERROR, (JxlDecoder* dec, const JxlColorEncoding* color),
          (dec, color))
// DFV's own, which build_deps.py puts into libjxl.
extern "C" JxlDecoderStatus JxlDecoderDfvBegin(JxlDecoder* dec, size_t* unit);
extern "C" JxlDecoderStatus JxlDecoderDfvRow(JxlDecoder* dec, size_t row, size_t* border);
DFV_GUARD(JxlDecoderStatus, JxlDecoderDfvBegin, JXL_DEC_ERROR, (JxlDecoder* dec, size_t* unit), (dec, unit))
DFV_GUARD(JxlDecoderStatus, JxlDecoderDfvRow, JXL_DEC_ERROR, (JxlDecoder* dec, size_t row, size_t* border), (dec, row, border))

// ---- the encoder ----------------------------------------------------------

DFV_GUARD(JxlEncoder*, JxlEncoderCreate, nullptr, (const JxlMemoryManager* memory), (memory))
DFV_GUARD(JxlEncoderStatus, JxlEncoderSetBasicInfo, JXL_ENC_ERROR, (JxlEncoder* enc, const JxlBasicInfo* info), (enc, info))
DFV_GUARD(JxlEncoderStatus, JxlEncoderSetColorEncoding, JXL_ENC_ERROR, (JxlEncoder* enc, const JxlColorEncoding* color),
          (enc, color))
DFV_GUARD(JxlEncoderFrameSettings*, JxlEncoderFrameSettingsCreate, nullptr,
          (JxlEncoder* enc, const JxlEncoderFrameSettings* source), (enc, source))
DFV_GUARD(JxlEncoderStatus, JxlEncoderFrameSettingsSetOption, JXL_ENC_ERROR,
          (JxlEncoderFrameSettings* settings, JxlEncoderFrameSettingId option, int64_t value), (settings, option, value))
DFV_GUARD(JxlEncoderStatus, JxlEncoderSetFrameLossless, JXL_ENC_ERROR, (JxlEncoderFrameSettings* settings, JXL_BOOL lossless),
          (settings, lossless))
DFV_GUARD(JxlEncoderStatus, JxlEncoderSetFrameDistance, JXL_ENC_ERROR, (JxlEncoderFrameSettings* settings, float distance),
          (settings, distance))
DFV_GUARD(JxlEncoderStatus, JxlEncoderAddImageFrame, JXL_ENC_ERROR,
          (const JxlEncoderFrameSettings* settings, const JxlPixelFormat* format, const void* buffer, size_t size),
          (settings, format, buffer, size))
DFV_GUARD(JxlEncoderStatus, JxlEncoderSetOutputProcessor, JXL_ENC_ERROR, (JxlEncoder* enc, JxlEncoderOutputProcessor output),
          (enc, output))
DFV_GUARD(JxlEncoderStatus, JxlEncoderAddChunkedFrame, JXL_ENC_ERROR,
          (const JxlEncoderFrameSettings* settings, JXL_BOOL last, JxlChunkedFrameInputSource input), (settings, last, input))
DFV_GUARD(JxlEncoderStatus, JxlEncoderProcessOutput, JXL_ENC_ERROR, (JxlEncoder* enc, uint8_t** next_out, size_t* avail_out),
          (enc, next_out, avail_out))

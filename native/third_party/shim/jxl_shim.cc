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
#include <atomic>
#include <cstddef>
#include <cstdint>

#include "jxl/decode.h"
#include "jxl/encode.h"
#include "jxl/parallel_runner.h"

namespace {
std::atomic<uint32_t> caught{0};
}  // namespace

// How many exceptions were stopped here so far, in the whole process.
extern "C" uint32_t dfv_jxl_caught() { return caught; }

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
DFV_GUARD(JxlEncoderStatus, JxlEncoderProcessOutput, JXL_ENC_ERROR, (JxlEncoder* enc, uint8_t** next_out, size_t* avail_out),
          (enc, next_out, avail_out))

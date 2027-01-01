// For the tests only (dfv_engine/tests/clib.rs): libjxl's struct layouts as
// the compiler sees them, against the hand-written bindings, which of
// highway's targets libjxl really dispatched to, and work that throws for the
// shim's runner. Built by `build_app.ps1 -Deps` with libjxl's own headers and
// its own list of disabled targets.
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <new>

#include "hwy/targets.h"
#include "jxl/codestream_header.h"
#include "jxl/color_encoding.h"
#include "jxl/encode.h"
#include "jxl/memory_manager.h"
#include "jxl/parallel_runner.h"
#include "jxl/types.h"

// 1 SSE2, 2 SSE4, 3 AVX2, 4 AVX-512, 5 any of NEON's, 6 any of SVE's; 0 when
// nothing was dispatched since the start or the last change of the hold.
extern "C" int dfv_probe_hwy_level() {
  const hwy::ChosenTarget& chosen = hwy::GetChosenTarget();
  if (!chosen.IsInitialized()) return 0;
  // Index 0 means "not chosen yet"; index 1 is the lowest of the shifted bits.
  const int64_t target = int64_t{1} << (chosen.GetIndex() - 1 + HWY_HIGHEST_TARGET_BIT + 1 - HWY_MAX_DYNAMIC_TARGETS);
#if HWY_ARCH_X86
  if (target >= HWY_SSSE3) return 1;
  if (target == HWY_SSE4) return 2;
  if (target == HWY_AVX2) return 3;
  return 4;
#else
  return target & HWY_ALL_NEON ? 5 : target & HWY_ALL_SVE ? 6 : 1;
#endif
}

extern "C" JxlParallelRetCode dfv_jxl_run(void* user, void* opaque, JxlParallelRunInit init, JxlParallelRunFunction run,
                                          uint32_t start, uint32_t end);

// libjxl's side of one parallel step over the values 0 to 63 with `runner` (a
// DfvJxlRunner), whose work throws at the value `at` (-1: before the first;
// 64 or more: nowhere). The runner's answer; in `done` how many values went
// well.
extern "C" int dfv_probe_jxl_throws(void* runner, int at, int* done) {
  struct Work {
    int at;
    std::atomic<int> done{0};
  } work{at};
  const auto init = [](void* opaque, size_t) -> JxlParallelRetCode {
    if (static_cast<Work*>(opaque)->at < 0) throw std::bad_alloc();
    return JXL_PARALLEL_RET_SUCCESS;
  };
  const auto run = [](void* opaque, uint32_t value, size_t) {
    Work* w = static_cast<Work*>(opaque);
    if (static_cast<int>(value) == w->at) throw std::bad_alloc();
    w->done++;
  };
  const int got = dfv_jxl_run(runner, &work, init, run, 0, 64);
  *done = work.done;
  return got;
}

// Sizes and offsets in the order the test expects; returns how many.
extern "C" size_t dfv_probe_jxl_layout(size_t* out) {
  const size_t v[] = {
      sizeof(JxlBasicInfo),
      offsetof(JxlBasicInfo, xsize),
      offsetof(JxlBasicInfo, bits_per_sample),
      offsetof(JxlBasicInfo, uses_original_profile),
      offsetof(JxlBasicInfo, orientation),
      offsetof(JxlBasicInfo, num_color_channels),
      offsetof(JxlBasicInfo, alpha_bits),
      offsetof(JxlBasicInfo, preview),
      offsetof(JxlBasicInfo, animation),
      offsetof(JxlBasicInfo, intrinsic_xsize),
      offsetof(JxlBasicInfo, padding),
      sizeof(JxlPixelFormat),
      offsetof(JxlPixelFormat, data_type),
      offsetof(JxlPixelFormat, endianness),
      offsetof(JxlPixelFormat, align),
      sizeof(JxlColorEncoding),
      offsetof(JxlColorEncoding, white_point_xy),
      offsetof(JxlColorEncoding, transfer_function),
      offsetof(JxlColorEncoding, gamma),
      offsetof(JxlColorEncoding, rendering_intent),
      sizeof(JxlBitDepth),
      offsetof(JxlBitDepth, bits_per_sample),
      sizeof(JxlExtraChannelInfo),
      offsetof(JxlExtraChannelInfo, alpha_premultiplied),
      offsetof(JxlExtraChannelInfo, cfa_channel),
      sizeof(JxlMemoryManager),
      offsetof(JxlMemoryManager, free),
      sizeof(JxlChunkedFrameInputSource),
      offsetof(JxlChunkedFrameInputSource, get_color_channel_data_at),
      offsetof(JxlChunkedFrameInputSource, release_buffer),
      sizeof(JxlEncoderOutputProcessor),
      offsetof(JxlEncoderOutputProcessor, seek),
      offsetof(JxlEncoderOutputProcessor, set_finalized_position),
  };
  for (size_t i = 0; i < sizeof(v) / sizeof(*v); i++) out[i] = v[i];
  return sizeof(v) / sizeof(*v);
}

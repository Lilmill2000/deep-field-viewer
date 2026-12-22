// libjxl picks its code through highway, whose switch is a C++ function: this
// gives it a C name (dfv_engine/src/clib/jxl.rs, PHASE5_DESIGN 3.4). Built by
// `build_app.ps1 -Deps` against the highway inside libjxl's tree.
#include <cstdint>

#include "hwy/targets.h"

// Hold everything built on highway to `level` and below: 1 SSE2, 2 SSE4, 3
// AVX2; anything else lifts the hold. For work started afterwards, and only
// while nothing built on highway is at work: DisableTargets writes a plain
// variable. A better target has a lower bit.
extern "C" void dfv_hwy_hold(int level) {
  const int64_t held = level == 1 ? HWY_SSE2 - 1 : level == 2 ? HWY_SSE4 - 1 : level == 3 ? HWY_AVX2 - 1 : 0;
  hwy::DisableTargets(held);
}

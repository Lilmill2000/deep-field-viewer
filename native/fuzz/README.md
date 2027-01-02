# Fuzzing what strangers say to dfv-server

`head` (requests), `options` (the options of a request), `wire` (a worker's lines). On
Linux, with the C libraries built (`third_party/build_deps.py`) and a C++ compiler:

    sh fuzz/run.sh head 1200        # seconds

It needs no nightly compiler and no `cargo fuzz` (which works as well, with one): the
script gives rustc the same switches. What it finds is put in `fuzz/artifacts`.

# Using Deep Field Viewer's engine in your own program

What opens, shrinks and converts pictures in Deep Field Viewer can do the same for other programs: a gallery, a file manager, a web application, a script. It runs on your machine or your users', inside your program or beside it. Nobody hosts anything, and no picture leaves the machine.

It reads the formats in [the README's list](../README.md#formats), camera RAW, Photoshop, DICOM and JPEG XL among them, and writes those marked there.

## Which way in

| | For | System |
|---|---|---|
| [`dfv-server`](SERVER.md), a program that is asked over HTTP or a Unix socket | any language; pictures from strangers, as each is read in a locked-in process of its own | Linux |
| [The C library `deepfield`](#the-c-library) | programs that want it inside themselves, for files they trust | Linux, Windows, macOS |
| [The command line](#the-command-line) | scripts | Linux, Windows, macOS |

All three are the same engine. The server and the library take the same options, in the same words.

**State:** server and library are version 1.0.0 and have not been released: they are built from this repository. The command line is part of every [download](../README.md#download).

There is no package for Rust, Python or Node. The engine can't be a crate on crates.io, as it is built with changed copies of some crates, which Cargo doesn't pass on. Rust programs use the C library or the server.

## The C library

One header, [`deepfield.h`](../native/dfv_lib/deepfield.h), which describes every function, and one library.

```c
#include <stdio.h>
#include "deepfield.h"

int main(void) {
    dfe_input in = {0};
    dfe_output *out = NULL;
    in.path = "photo.cr2";
    int status = dfe_thumbnail(&in, "width=256&height=256", NULL, &out);
    if (status == 0) {
        FILE *f = fopen("small.jpg", "wb");
        fwrite(dfe_data(out), 1, dfe_size(out), f);
        fclose(f);
    } else {
        fprintf(stderr, "%d: %s\n", status, dfe_message(out));
    }
    dfe_free(out);
    return status != 0;
}
```

The whole example is [here](../native/dfv_lib/examples/thumbnail.c).

- **In:** a file by its path, or its bytes in memory. **Out:** a file in memory, or with `dfe_pixels` plain pixels, for a program that draws them itself: RGBA with 8 bits each, sRGB, upright, `dfe_width() * 4` bytes a row. It takes the options of a thumbnail but for `format` and `quality`.
- **Options** are those of the server, as one text: [the table](SERVER.md#options). Two exist only here, and every function that takes options takes them:
  - `threads`: the most threads for this call, 1 to 1024. Without it, as many as the picture is worth on this machine. Calls that overlap share the processors anyway. A JPEG made much smaller comes out a little different with one thread than with more, too little to see (52 dB alike in the one measured): with `threads=1` the same call gives the same bytes every time; with more, that depends on what else is at work.
  - `memory_mb`: about the most memory for this call, in megabytes. Without it, what the machine has free. With too little of it, 16 bits and transparency are given up first, which `dfe_message` says (for 6 megapixels below about 120 MB and 80 MB). A picture that needs still more goes through a temporary file where its reader can do that; else the call gives 507.
- **The answer** is 0, or one of the server's [status numbers](SERVER.md#answers); `dfe_message` says it in words. After a 0 it is empty, or says what was lost or is missing, of pixels too: look at it if that matters to you.
- **Threads:** any may call, also one with little stack, as the work is done on threads of the library's own; and calls may overlap. A call can be stopped from another thread (`dfe_stop_now`).

What you have to know before you choose it:

- **No sandbox.** A file that brings a reader down brings your program down. For strangers' files take `dfv-server`.
- It can't be unloaded, and it can't be used in a child made by `fork` after the parent has called it: calls give 501 there. That concerns Python's `multiprocessing` with `fork`, and web servers that load their modules before they fork.
- It sets a handler for SIGBUS on Linux and macOS, and an exception handler on Windows. The header says more.

### Linking with it

The archive of the library holds `include/`, `lib/` (on Windows also `bin/` with the DLL), `examples/` and the licences. It can lie anywhere.

```sh
cc program.c $(PKG_CONFIG_PATH=deepfield-1.0.0/lib/pkgconfig pkg-config --cflags --libs deepfield)
```

```cmake
find_package(Deepfield 1.0 REQUIRED)    # with -DCMAKE_PREFIX_PATH=.../deepfield-1.0.0
target_link_libraries(program PRIVATE Deepfield::deepfield)
```

From Python, without anything to compile:

```python
import ctypes

class Input(ctypes.Structure):
    _fields_ = [("path", ctypes.c_char_p), ("data", ctypes.c_void_p), ("size", ctypes.c_size_t)]

lib = ctypes.CDLL("libdeepfield.so.1")
lib.dfe_data.restype, lib.dfe_size.restype, lib.dfe_message.restype = ctypes.c_void_p, ctypes.c_size_t, ctypes.c_char_p
for f in (lib.dfe_data, lib.dfe_size, lib.dfe_message, lib.dfe_free):
    f.argtypes = [ctypes.c_void_p]

out = ctypes.c_void_p()
status = lib.dfe_thumbnail(ctypes.byref(Input(path="photo.cr2".encode())), b"width=256&height=256", None, ctypes.byref(out))
if status:
    raise SystemExit(lib.dfe_message(out).decode())
open("small.jpg", "wb").write(ctypes.string_at(lib.dfe_data(out), lib.dfe_size(out)))
lib.dfe_free(out)
```

### Building it

On Linux `packaging/server/build.sh program` and `package`, as in [SERVER.md](SERVER.md#building-it). On any system, once the libraries are built ([README](../README.md#build-from-source)), in `native`:

```sh
cargo build --release --locked -p dfv_lib
```

Build it by itself, not together with the other packages: otherwise internal functions are among its exports. `native/dfv_lib/check.py` looks a finished library over.

## The command line

```sh
dfv convert photo.cr2 small.jpg
dfv info photo.cr2 --json
dfv formats --json
```

`--fit 256x256` makes it smaller so that it fits in there, `--cover` so that it fills that. (Both are newer than version 2.0.0.) `dfv --help` has the rest. On Windows the program is `"Deep Field Viewer"`, on a Mac it is inside the app ([README](../README.md#on-the-command-line)).

### File managers on Linux

[`dfv.thumbnailer`](../packaging/linux/dfv.thumbnailer) has file managers such as Nautilus draw their small pictures with `dfv`. They start it in a sandbox that shows only `/usr`, so both must be installed there, by a package of the distribution; the downloads can't do that. A recipe for Arch Linux is [prepared](../packaging/server/arch/deep-field-viewer.PKGBUILD), and published nowhere.

## Licence

[MIT](../LICENSE), also for programs that are sold or closed. The engine contains parts of others, each under its own licence; all ask that their notice is passed on. So ship the `licences.txt` that lies beside the server or the library with your program. Of the RAW reader some files are under the CDDL 1.0 and its list of cameras is under CC-BY-SA 3.0: that concerns changes to those files and that list, not your program.

# dfv-server

The engine of Deep Field Viewer without its window, as a program that other programs ask for pictures. You run it yourself, on the machine where your program runs or beside it. It is not a service on the internet: it fetches nothing, sends nothing anywhere, and keeps no picture once it has answered.

It takes a picture file in an HTTP request and answers with a preview, another format, or facts about the picture. It opens what Deep Field Viewer opens on Linux. Linux only, x86-64 and 64-bit Arm. For the other ways into the engine (a C library, the command line) see [EMBED.md](EMBED.md).

**State:** version 1.0.0 has not been released. There is no download and no container in a registry yet; both are built from this repository ([below](#building-it)). The archive and its examples were tried in containers of Debian 13, Ubuntu 24.04, Fedora 45 and Arch on x86-64, and the container in Docker 29. Nobody has run it on Arm yet, nor on a small home server.

## Starting it

### As a program

Unpack `dfv-server-1.0.0-linux-x64.tar.gz` and start it:

```sh
./dfv-server
```

It listens on `127.0.0.1:8790`, where only programs on the same machine can reach it. It needs glibc 2.28 or later, and for its full sandbox Linux 5.13 or later with Landlock switched on. Without that it refuses to start and says why ([below](#safety)).

The archive has two units for systemd, and `INSTALL.txt` in it says how to put them in place: one for the whole machine, under a user that exists only while it runs, and one for your own programs, with a Unix socket in your session's folder instead of a port. The first takes its settings from `/etc/dfv-server.env`. Make that file with `install -m 600 /dev/null /etc/dfv-server.env` before a token goes into it, else every user of the machine can read it.

### As a container

```sh
export DFV_SERVER_TOKEN=$(openssl rand -hex 24)
docker run -d --name dfv-server --restart unless-stopped \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  --memory 2g --memory-swap 2g --pids-limit 512 \
  -v dfv-work:/work -e DFV_SERVER_TOKEN \
  -p 127.0.0.1:8790:8790 dfv-server:1.0.0
```

- In the container it listens on every address, so it **doesn't start without a token**.
- If only other containers ask it, leave out `-p` and put them into one network (`--network NAME`). Its address is then `http://dfv-server:8790`.
- `/work` holds the files while they are worked on. It must be a volume, as in the line above, or a folder that belongs to user 65532. A folder of another user's is refused with a message. A tmpfs works too (`--tmpfs /work:uid=65532,mode=700`), but what lies there counts as memory.
- 2 GB are enough for thumbnails of all common photos. Large ones to AVIF need more: a camera RAW file of 32 megapixels about 1 GB for that alone, one of 45 megapixels 1.3 GB, which a server with 2 GB can't give (507). Take `--memory 3g --memory-swap 3g` for the first and `4g` for the second.
- It has a health check of its own (`docker ps` shows `healthy`).
- It is 72 MB unpacked, and the program 38 MB of that; the rest is the C library it stands on and the DejaVu fonts, for drawings and PDFs that bring none. Just started and waiting it took 5 to 12 MB of memory.

## Asking it

With curl:

```sh
curl --data-binary @photo.cr2 -o small.jpg \
  "http://127.0.0.1:8790/v1/thumbnail?width=256&height=256"
```

With Python's standard library:

```python
import urllib.request
picture = open("photo.cr2", "rb").read()
small = urllib.request.urlopen("http://127.0.0.1:8790/v1/thumbnail?width=256&height=256", picture).read()
```

Over a Unix socket (`--socket /run/user/1000/dfv-server.sock`): `curl --unix-socket /run/user/1000/dfv-server.sock "http://localhost/v1/..."`. Longer examples, with the token and with errors, are in `examples/` of the archive ([here](../packaging/server/examples)).

The body of the request is the file itself, no form. What kind of picture it is, is found from its content. HTTP/1.1, one request for each connection.

| Request | Answer |
|---|---|
| `GET /health` | `{"status":"ok","version":"1.0.0"}`. Needs no token |
| `GET /v1/status` | how it is: version, sandbox, memory, pictures at work, waiting, done and failed, the largest file and picture it takes |
| `GET /v1/formats` | every format, its file extensions and MIME types, and whether it can be read and written here |
| `POST /v1/info` | facts about the picture, as JSON: format, size, pages and more |
| `POST /v1/thumbnail` | a small picture: upright, in sRGB, without the photo's details (no place, no camera), never larger than the original, of several pages the first |
| `POST /v1/convert` | the picture in another format |

With a token, each request but `/health` needs the header `Authorization: Bearer THE_TOKEN`.

### Options

They stand in the address: `?width=800&format=webp`. An option that doesn't exist, or that is there twice, is an error.

| Option | `thumbnail` | `convert` | |
|---|---|---|---|
| `width`, `height` | one is needed | yes | 1 to 32768. The picture keeps its shape and fits into both |
| `fit` | yes | yes | `inside` (as just said), or `cover`: fills both, and what sticks out is cut off evenly. For `convert` also `stretch`. The last two need both sides |
| `enlarge` | | yes | `true`: may become larger than it is. Default `false` |
| `format` | yes | needed | `thumbnail`: `auto` (PNG if there is transparency, else JPEG), `jpeg`, `png`, `webp`, `avif`. `convert`: the key of a format that `/v1/formats` says can be written |
| `quality` | yes | yes | 1 to 100, on Deep Field Viewer's scale: the same number looks alike in each format. `thumbnail`: 80, and passed over where a format has none. `convert`: the format's own default, and an error where it has none |
| `page` | yes | yes | from 1. Without it `convert` keeps all pages or frames that the format can hold. It picks pages, not the frames of an animation (`"moves":true` in `info`) |
| `name` | yes | yes | the file's name, or only `a.cr3`. You rarely need it: a file is known by its contents, camera RAW files too (CR3, CR2, NEF, ARW, RAF, ORF, RW2, PEF, DNG and others). A few kinds have nothing in them to be known by: WBMP, IM, old PICT files, DICOM without its header, and a RAW file that is a TIFF and doesn't say that it holds a sensor's data. Where that may be why a file is refused, the message asks for the name. A name that is given counts before the contents. Only its extension is used. `info` takes it, too |
| `crop` | | yes | `left,top,width,height` in pixels of the upright picture. One that reaches beyond it is an error |
| `angle` | | yes | with `crop`: turns that box by so many degrees clockwise about its middle, so what comes out is turned the other way: 90 gives the picture a quarter turn counter-clockwise. Corners outside the picture are filled up |
| `raw` | | yes | camera RAW: `sensor` (default), or `preview`, the JPEG that the camera put in |
| `lossless` | | yes | `true` or `false`, where the format has both |
| `subsampling` | | yes | JPEG: `444`, `422`, `420` |
| `depth` | | yes | `8`: 8 bits per channel, even if the format could hold more |
| `colour` | | yes | `auto` (default), or `srgb` |
| `ppi` | | yes | what is written into the file as its resolution |
| `metadata` | | yes | `keep` (default), `no-location`, `none` |

### Answers

A picture comes with `Content-Type`, `Content-Length`, `Image-Width`, `Image-Height`, `DFV-Pages`, sometimes `DFV-Note` (what was lost, in words), `DFV-Request` (its number in the log) and `Server-Timing`.

Everything else is an error, and looks like this:

```json
{"error":{"code":"damaged","message":"..."},"status":422}
```

| Status | Code | |
|---|---|---|
| 400 | `bad_request` | an option is wrong; the message says which |
| 401, 403 | `unauthorized`, `forbidden` | the token is missing or wrong; the request comes from a web page (it has an `Origin` header) |
| 404, 405, 411 | `no_such_address`, `bad_method`, `length_required` | |
| 408, 431 | `too_slow`, `headers_too_large` | of a file, 64 KB have to arrive in every 30 seconds, and all of it in 10 minutes. An answer has to be taken as fast |
| 413 | `too_large` | the file is larger than `--max-body` |
| 415 | `unsupported` | no kind of picture that it opens here |
| 422 | `damaged`, `too_many_pixels`, `no_such_page` | |
| 500 | `crashed` | the file brought its worker down. The server goes on |
| 501 | `not_available` | |
| 503 | `busy` | too many wait already. Try again after `Retry-After` seconds |
| 504, 507 | `timeout`, `no_memory` | |

Trying again helps with 503, and at times with 504 and 507. With 413, 415 and 422 the same file gets the same answer.

### Programs that speak to Imaginary

It also answers at some of the addresses of [Imaginary](https://github.com/h2non/imaginary), so that a program written for that can be given dfv-server's address instead: `POST /pipeline`, `/convert`, `/autorotate`, `/fit`, `/resize`, `/thumbnail`, `/crop`, `/smartcrop` and `/info`, with the picture as the body and the token as `API-Key` or `?key=`. Options and errors are Imaginary's there, and it writes JPEG, PNG, WebP and TIFF. The same requests were sent to both (`native/ci/server_imaginary.py`; the real one was the container of Nextcloud All-in-One). What differs on purpose:

- `smartcrop` takes the middle. It doesn't look for what matters in the picture.
- Pictures are always made upright first, also with `norotation`.
- `resize` with both sides gives the picture alone. Imaginary fills the rest of the box with a border.
- Several sizes in one `pipeline` are made in one step, so a side may be a pixel longer or shorter. Operations that can't be joined into one step get 501.
- `crop` with `force` and one side never makes the picture larger.
- With `ignore_failure` a failure is still told as an error, not as an empty 200.
- Transparency is white in a JPEG (and other formats without it). Imaginary's is black.
- `name`, which Imaginary passes over, is taken as in `/v1`: for the few kinds that only it tells.
- `/info` tells of a CMYK picture what comes out of it (`srgb`, 3 channels), and calls grey with 16 bits `b-w`. Imaginary says `cmyk` with 4, and `grey16`.
- The colour profile is left out also without `stripmeta`, as the colours are brought to sRGB.
- It reads more kinds of picture, and larger ones than 222 megapixels, and refuses some requests that make no sense.
- Left out (501): `/extract`, `/rotate`, `/enlarge`, `/zoom`, `/blur`, `/flip`, `/flop`, `/watermark`, `/watermarkimage`, a form (multipart) as the body, and fetching pictures from addresses or folders (`url=`, `file=`).

## All settings

As options, or in the environment: `--max-body 100M` is `DFV_SERVER_MAX_BODY=100M`. There is no configuration file.

| Option | Default | |
|---|---|---|
| `--listen ADDRESS:PORT` | `127.0.0.1:8790` | another address than the machine's own needs a token, or `--no-token` |
| `--socket PATH` | | a Unix socket instead, open to its user and group |
| `--token-file PATH` | | or `DFV_SERVER_TOKEN`. It can't be given on the command line, where others on the machine could read it |
| `--no-token` | | serve everyone who can reach it |
| `--max-body` | 256M | the largest file |
| `--max-pixels`, `--max-out-pixels` | 1000M, 100M | the largest picture, sent and made (M: a million) |
| `--timeout`, `--convert-timeout` | 60, 300 | seconds of work on a thumbnail, on a conversion |
| `--queue-timeout` | 50 | seconds of waiting before that |
| `--memory` | three quarters | of what the machine or the container has: for all pictures together |
| `--jobs` | | pictures at the same time: as many as there are processors, and no more than one for each 192 MB. 2 with 2 processors and 2 GB |
| `--queue`, `--connections` | 64, 128 | pictures that may wait, and connections |
| `--spool` | 2G | for all files that wait, on the disk |
| `--scratch` | 4G | for **each** file that the work puts on the disk, and at most half of what is free there. It is no limit for all of them together: [Safety](#safety) |
| `--spare` | 1 | workers started ahead (2 from 8 processors on) |
| `--work DIR` | | where files are put down: systemd's folder for it, or `/var/tmp/dfv-server-<user>` |
| `--allow-weaker-sandbox` | | see [Safety](#safety) |

`dfv-server check` asks the server that runs with the same settings whether it is well, and ends with 0 or 1. The log goes to standard error: for each request a line with its number, address, kind, sizes, time and status, and never a file's name, an option or the token.

## Safety

Reading pictures from strangers is risky: readers of picture formats have had holes again and again. So each picture is read by a process of its own, which is used once and then ended. Before it gets the file it locks itself in: it can read the system's libraries and fonts and write into one empty folder, has no network, can't start programs, and has a limit for its memory, its time and the size of each file (Landlock, seccomp and the system's limits). The server itself never looks into a picture, and takes from a worker only answers that fit what was asked.

What the system has no limit for, the server looks at ten times a second, and ends a worker that has more than 64 threads and 4 for each processor, more than 1,000 files, or 64 MB more memory than it was given. If less than 512 MB are left on the disk, it ends workers one at a time, the one with the most in its folder first.

What a picture can still do if it takes over its worker:

- Give a wrong answer for itself, and use its time and memory up. A picture that says it needs all the memory is made alone, so the others wait for as long as `--timeout` (or `--convert-timeout`), and get 503 after `--queue-timeout`.
- Take more than its share for a tenth of a second. Files without a name are not seen in its folder: then the newest worker is ended first.
- Ask whether a file whose path it knows exists, and how large it is. It can't read it.
- With `"partial"`, where Landlock is missing: **read whatever the server's user can read**, the token too, and change it where that user may. Started as root, that is everything on the machine or in the container. Don't use that for pictures from strangers, unless a container holds nothing else.


- `/v1/status` says `"sandbox":"full"` when all of that is in place.
- Where the system lacks a part of it (an older kernel, a container with an older security profile), the server **doesn't start**. With `--allow-weaker-sandbox` it does, makes one picture at a time, and says `"partial"`.
- It speaks no TLS. If others than your own machine or a container network are to reach it, put a reverse proxy before it that takes in the whole request first, and use a token. By itself, whoever can reach it can keep others out: 160 connections that say nothing are enough, each for 10 seconds.

## HEIC

iPhone photos (HEIC) need a decoder that isn't in the program, nor in the container. As a program it uses the system's libheif with libde265, if they are installed. The container has none, so it **doesn't open HEIC**. `/v1/formats` says what yours opens.

## With Nextcloud

There is an app that lets Nextcloud 34 and 35 ask dfv-server: [Deep Field Previews](../integrations/nextcloud/dfv_previews/README.md).

## Building it

On Linux, as in [the README](../README.md#build-from-source): first the libraries, then, in place of the program,

```sh
bash packaging/server/build.sh program    # dfv-server and the C library
bash packaging/server/build.sh package    # both archives, in build/server/release
bash packaging/server/build.sh image      # the container, in this machine's Docker
```

`program` wants the container manylinux_2_28, as Deep Field Viewer's own downloads do. [server.yml](../.github/workflows/server.yml) shows every step. To try it only: `cargo build --release --locked -p dfv_server` in `native`.

Its licence is [MIT](../LICENSE). What it is made of is named in `licences.txt` beside it ([x86-64](../native/third_party/notices/engine-linux-x64.txt), [Arm](../native/third_party/notices/engine-linux-arm64.txt)).

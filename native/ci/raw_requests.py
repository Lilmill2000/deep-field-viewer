"""A review tool: raw requests that two programs could read in two ways, and what the server answers. In native/ci: python3 raw_requests.py"""
import socket,sys
from serving import *
T="Authorization: Bearer "+TOKEN+"\r\n"
with Server("../target/release/dfv-server") as s:
    def go(name, raw):
        c=socket.create_connection(("127.0.0.1",s.port),15); c.sendall(raw); c.settimeout(15); d=b""
        try:
            while x:=c.recv(65536): d+=x
        except OSError as e: d+=repr(e).encode()
        print(f"{name:32}", d.count(b"HTTP/1.1 "), d.split(b"\r\n")[0].decode(), d.split(b"\r\n\r\n",1)[-1][:110])
    P="POST /v1/info HTTP/1.1\r\nHost: x\r\n"+T
    G="GET /v1/status HTTP/1.1\r\nHost: x\r\n"+T
    B="P6 1 1 255\nabc"; L=len(B)
    for name, raw in {
        "good": P+f"Content-Length: {L}\r\n\r\n"+B, "space before colon": P+f"Content-Length : {L}\r\n\r\n"+B, "fold": P+f"Content-Length:\r\n {L}\r\n\r\n"+B,
        "TE space": P+"Transfer-Encoding : chunked\r\n\r\n0\r\n\r\n", "TE tab": P+"Transfer-Encoding:\tchunked\r\n\r\n0\r\n\r\n", "TE identity,chunked": P+"Transfer-Encoding: identity, chunked\r\n\r\n0\r\n\r\n",
        "TE xchunked": P+"Transfer-Encoding: xchunked\r\n\r\n0\r\n\r\n", "TE VT": P+"Transfer-Encoding: \x0bchunked\r\n\r\n0\r\n\r\n", "CL +": P+f"Content-Length: +{L}\r\n\r\n"+B, "CL list": P+f"Content-Length: {L}, {L}\r\n\r\n"+B,
        "CL NUL": P+f"Content-Length: {L}\0\r\n\r\n"+B, "CL_": P+f"Content_Length: 3\r\nContent-Length: {L}\r\n\r\n"+B, "two CL alike": P+f"Content-Length: {L}\r\ncontent-length: {L}\r\n\r\n"+B,
        "chunk 0x": P+"Transfer-Encoding: chunked\r\n\r\n0xE\r\n"+B+"\r\n0\r\n\r\n", "chunk space": P+"Transfer-Encoding: chunked\r\n\r\nE \r\n"+B+"\r\n0\r\n\r\n", "chunk LF": P+"Transfer-Encoding: chunked\r\n\r\nE\n"+B+"\n0\n\n",
        "chunk longer": P+"Transfer-Encoding: chunked\r\n\r\nD\r\n"+B+"\r\n0\r\n\r\n", "two requests": P+f"Content-Length: {L}\r\n\r\n"+B+G+"\r\n", "GET with a body": G+"Content-Length: 5\r\n\r\nabcde"+G+"\r\n",
        "absolute": "GET http://x/v1/status HTTP/1.1\r\nHost: y\r\n"+T+"\r\n", "other host, no token": "GET /v1/status HTTP/1.1\r\nHost: evil.example\r\n\r\n", "other host": "GET /v1/status HTTP/1.1\r\nHost: evil.example:1\r\n"+T+"\r\n",
        "HTTP/1.0 chunked": "POST /v1/info HTTP/1.0\r\n"+T+"Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n", "HTTP/2.0": "GET /health HTTP/2.0\r\nHost: x\r\n\r\n", "bare CR": "GET /health HTTP/1.1\r\nHost: x\rX: y\r\n\r\n", "//health": "GET //health HTTP/1.1\r\nHost: x\r\n\r\n",
        "two tokens": G+"Authorization: Bearer x\r\n\r\n", "encoded path": "GET /%68ealth HTTP/1.1\r\nHost: x\r\n\r\n", "key in query, ours": "GET /v1/status?key="+TOKEN+" HTTP/1.1\r\nHost: x\r\n\r\n",
    }.items(): go(name, raw.encode("latin1"))
    print(s.log()[-900:])

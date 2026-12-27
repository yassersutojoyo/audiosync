"""An RTSP peer that lets a sender connect and turns its session down.

receiver.py <port> password|refuse: ANNOUNCE gets a 401 challenge, or a 403.
"""
import socketserver
import sys
import time

PORT, MODE = int(sys.argv[1]), sys.argv[2]
PUBLIC = "Public: ANNOUNCE, SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER\r\n"


class Peer(socketserver.StreamRequestHandler):
    def handle(self):
        while True:
            line = self.rfile.readline().decode("latin-1").strip()
            if not line:
                return
            headers = {}
            while True:
                header = self.rfile.readline().decode("latin-1").strip()
                if not header:
                    break
                name, _, value = header.partition(":")
                headers[name.lower()] = value.strip()
            self.rfile.read(int(headers.get("content-length", 0)))
            if line.startswith("OPTIONS"):
                answer, extra = "200 OK", PUBLIC
            elif MODE == "password":
                answer, extra = "401 Unauthorized", 'WWW-Authenticate: Digest realm="raop", nonce="0123456789abcdef"\r\n'
            else:
                answer, extra = "403 Forbidden", ""
            print(f"RECEIVER {time.time():.3f}  {line.split()[0]} -> {answer}", flush=True)
            reply = f"RTSP/1.0 {answer}\r\nCSeq: {headers.get('cseq', '0')}\r\n{extra}Content-Length: 0\r\n\r\n"
            self.wfile.write(reply.encode("latin-1"))


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


Server(("127.0.0.1", PORT), Peer).serve_forever()

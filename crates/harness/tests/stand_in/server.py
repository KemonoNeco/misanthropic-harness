"""Stands in for llama-server. server.py <port> answers until server.py <port> stop is called."""
import http.server
import sys
import threading
import urllib.request

port = int(sys.argv[1])
if len(sys.argv) > 2:
    urllib.request.urlopen(f"http://127.0.0.1:{port}/stop", timeout=10).read()
    sys.exit()


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        if self.path == "/stop":
            threading.Thread(target=self.server.shutdown).start()

    def log_message(self, *_):
        pass


http.server.HTTPServer(("127.0.0.1", port), Handler).serve_forever()

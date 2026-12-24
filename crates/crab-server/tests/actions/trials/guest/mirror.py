"""A TLS server for the cases `network` and `versions`. Usage: mirror.py <port> <certificate> <key> <directory>"""
import functools, http.server, ssl, sys

port, cert, key, root = int(sys.argv[1]), *sys.argv[2:5]


class Handler(http.server.SimpleHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass


server = http.server.ThreadingHTTPServer(("0.0.0.0", port), functools.partial(Handler, directory=root))
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(cert, key)
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()

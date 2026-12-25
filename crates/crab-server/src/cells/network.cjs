"use strict";
// A sandbox has no network. This process offers its job an HTTPS proxy on the
// loopback interface and passes each request to the host over stdio. The host
// checks the endpoint and opens the connection, so nothing here is trusted.
const { Duplex } = require("node:stream");
const http = require("node:http");
const http2 = require("node:http2");

const [port, streams] = process.argv.slice(1).map(Number);
let host;

function refuse(socket, status, reason) {
    const body = "Crab: " + reason + "\n";
    socket.end("HTTP/1.1 " + status + "\r\nContent-Type: text/plain\r\nContent-Length: " +
        Buffer.byteLength(body) + "\r\nConnection: close\r\n\r\n" + body);
}

const proxy = http.createServer((_, response) => {
    response.writeHead(403, { "Content-Type": "text/plain", Connection: "close" });
    response.end("Crab: Jobs can only use HTTPS.\n");
});
proxy.on("connect", (request, socket, head) => {
    let open = false;
    const tunnel = host.request({ ":method": "CONNECT", ":authority": request.url });
    socket.on("error", () => tunnel.close());
    socket.on("close", () => tunnel.close());
    tunnel.on("response", headers => {
        if (headers[":status"] !== 200) {
            refuse(socket, "403 Forbidden", headers["crab-reason"]);
            return tunnel.close();
        }
        open = true;
        socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
        tunnel.write(head);
        socket.pipe(tunnel).pipe(socket);
    });
    tunnel.on("error", () => {});
    tunnel.on("close", () => open ? socket.destroySoon()
        : refuse(socket, "502 Bad Gateway", "The host closed the connection."));
});
proxy.listen(port, "127.0.0.1", () => {
    // The host takes the first bytes as the sign that the proxy is ready.
    host = http2.connect("http://host", {
        createConnection: () => Duplex.from({ readable: process.stdin, writable: process.stdout }),
        peerMaxConcurrentStreams: streams,
    });
    host.on("error", () => process.exit(1));
    host.on("close", () => process.exit(0));
});

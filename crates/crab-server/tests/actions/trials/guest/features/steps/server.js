require("http").createServer((_, response) => response.end("hello")).listen(8123, "127.0.0.1")

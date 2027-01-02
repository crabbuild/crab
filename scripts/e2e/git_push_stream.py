"""Persistent smart HTTP writer with one fast-forward history per client."""
from base64 import b64encode
from hashlib import sha1
from http.client import HTTPSConnection
import random
import struct
import time
from urllib.parse import urlsplit
import zlib


def packet(data):
    return f"{len(data) + 4:04x}".encode() + data


def object_id(kind, body):
    return sha1(kind + b" " + str(len(body)).encode() + b"\0" + body).digest()


def packed(kind, body):
    size = len(body)
    header = bytearray([(kind << 4) | (size & 15)])
    size >>= 4
    while size:
        header[-1] |= 128
        header.append(size & 127)
        size >>= 7
    return header + zlib.compress(body)


def change(ref, parent, blob):
    """Create an ordinary SHA-1 Git pack with one file, tree and commit."""
    tree = b"100644 content\0" + object_id(b"blob", blob)
    tree_id = object_id(b"tree", tree).hex()
    who = "Writer <writer@example.test> 1700000000 +0000"
    commit = (f"tree {tree_id}\nparent {parent.decode()}\nauthor {who}\ncommitter {who}\n\n{ref}\n").encode()
    pack = (struct.pack(">4sII", b"PACK", 2, 3) + packed(1, commit) + packed(2, tree) + packed(3, blob))
    return object_id(b"commit", commit).hex().encode(), pack + sha1(pack).digest()


class PushStream:
    def __init__(self, url, token, context, ref):
        uri = urlsplit(url)
        if uri.scheme != "https" or uri.hostname not in ("127.0.0.1", "localhost"):
            raise ValueError("Expected the local HTTPS fixture")
        self.connection = HTTPSConnection(uri.hostname, uri.port, context=context, timeout=60)
        self.path = uri.path
        self.auth = "Basic " + b64encode(b"alice:" + token).decode()
        self.ref = ref
        self.random = random.Random(ref)
        self.old = b"0" * 40

    def close(self):
        self.connection.close()

    def push(self, parent):
        oid, pack = change(self.ref, parent, self.random.randbytes(1024))
        ref = self.ref.encode()
        command = b" ".join((self.old, oid, ref)) + b"\0report-status\n"
        body = packet(command) + b"0000" + pack
        headers = {"Authorization": self.auth}
        started = time.monotonic()
        self.connection.request("GET", self.path + "/info/refs?service=git-receive-pack", headers=headers)
        response = self.connection.getresponse()
        advertised = response.read()
        if response.status != 200 or b"report-status" not in advertised:
            raise RuntimeError(f"Receive discovery failed, HTTP {response.status}")
        headers["Content-Type"] = "application/x-git-receive-pack-request"
        self.connection.request("POST", self.path + "/git-receive-pack", body, headers)
        response = self.connection.getresponse()
        result = response.read()
        if response.status != 200 or result != packet(b"unpack ok\n") + packet(b"ok " + ref + b"\n") + b"0000":
            raise RuntimeError(f"Push lacked a successful report, HTTP {response.status}")
        self.old = oid
        return oid, started

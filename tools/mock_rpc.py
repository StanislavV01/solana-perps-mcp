#!/usr/bin/env python3
"""A tiny Solana JSON-RPC server that serves Drift accounts from *.b64 dumps.

Used by CI to exercise the real network path (curl transport, getProgramAccounts
filters, getMultipleAccounts) without touching mainnet:

    python3 tools/mock_rpc.py tests/fixtures/swift 8899 &
    solana-perps-mcp --rpc http://127.0.0.1:8899 account 7hMwrCyX6okcJT31A1Nc4QZ25SBouFa7mKwZcrRcyjcc
"""
import base64
import glob
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

ALPHABET = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
DRIFT = "dRiftyHA39MWEi3m9aunc5MzRF1JYuBsbn6VPcn33UH"


def b58encode(b):
    n = int.from_bytes(b, "big")
    s = ""
    while n:
        n, r = divmod(n, 58)
        s = ALPHABET[r] + s
    return "1" * (len(b) - len(b.lstrip(b"\0"))) + s


def b58decode(s):
    n = 0
    for c in s:
        n = n * 58 + ALPHABET.index(c)
    raw = n.to_bytes((n.bit_length() + 7) // 8, "big") if n else b""
    return b"\0" * (len(s) - len(s.lstrip("1"))) + raw


def load(directory):
    accounts = {}
    for i, path in enumerate(sorted(glob.glob(os.path.join(directory, "*.b64")))):
        data = base64.b64decode(open(path).read())
        stem = os.path.splitext(os.path.basename(path))[0]
        try:
            key = stem if len(b58decode(stem)) == 32 else None
        except ValueError:
            key = None
        if key is None:  # same synthetic address scheme as FixtureSource
            key = b58encode(bytes([0xF1] + [0] * 30 + [i]))
        accounts[key] = data
    return accounts


def account_json(data):
    return {"data": [base64.b64encode(data).decode(), "base64"], "executable": False,
            "lamports": 1, "owner": DRIFT, "rentEpoch": 0, "space": len(data)}


def matches(data, filters):
    for f in filters:
        if "dataSize" in f and len(data) != f["dataSize"]:
            return False
        if "memcmp" in f:
            want = b58decode(f["memcmp"]["bytes"])
            off = f["memcmp"]["offset"]
            if data[off:off + len(want)] != want:
                return False
    return True


class Handler(BaseHTTPRequestHandler):
    accounts = {}

    def log_message(self, *args):
        pass

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["content-length"])))
        method, params = req["method"], req.get("params", [])
        if method == "getProgramAccounts":
            filters = params[1].get("filters", []) if len(params) > 1 else []
            result = [{"pubkey": k, "account": account_json(d)}
                      for k, d in self.accounts.items() if matches(d, filters)]
        elif method == "getMultipleAccounts":
            result = {"context": {"slot": 1},
                      "value": [account_json(self.accounts[k]) if k in self.accounts else None for k in params[0]]}
        elif method == "getSlot":
            result = 1
        else:
            body = {"jsonrpc": "2.0", "id": req["id"], "error": {"code": -32601, "message": "Method not found"}}
            return self.reply(body)
        self.reply({"jsonrpc": "2.0", "id": req["id"], "result": result})

    def reply(self, body):
        raw = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


if __name__ == "__main__":
    Handler.accounts = load(sys.argv[1])
    port = int(sys.argv[2]) if len(sys.argv) > 2 else 8899
    HTTPServer(("127.0.0.1", port), Handler).serve_forever()

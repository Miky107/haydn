"""A tiny stdio language server for the document symbol adapter's tests.

It lists `def` and `class` lines as symbols nested by indentation. Modes:
--utf-16 and --utf-8 negotiate that encoding and answer hierarchically,
--flat answers SymbolInformation in the default encoding, and
--no-symbols advertises no document symbols.
"""

import json
import re
import sys

MODE = sys.argv[1]
DECLARATION = re.compile(r"^(\s*)(def|class)\s+(\w+)")


def read():
    length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line == b"\r\n":
            break
        key, value = line.decode().split(":", 1)
        if key.lower() == "content-length":
            length = int(value)
    return json.loads(sys.stdin.buffer.read(length))


def write(message):
    body = json.dumps({"jsonrpc": "2.0", **message}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()


def width(text):
    if MODE == "--utf-8":
        return len(text.encode())
    return len(text.encode("utf-16-le")) // 2


def symbols(text):
    lines = text.split("\n")
    roots, stack = [], []
    for number, line in enumerate(lines):
        match = DECLARATION.match(line)
        if not match:
            continue
        indent = len(match.group(1))
        last = number
        for later in range(number + 1, len(lines)):
            body = lines[later]
            if body.strip() and len(body) - len(body.lstrip()) <= indent:
                break
            if body.strip():
                last = later
        symbol = {
            "name": match.group(3),
            "kind": 5 if match.group(2) == "class" else 12,
            "range": {
                "start": {"line": number, "character": width(line[:indent])},
                "end": {"line": last, "character": width(lines[last])},
            },
            "children": [],
            "indent": indent,
        }
        while stack and stack[-1]["indent"] >= indent:
            stack.pop()
        if stack:
            symbol["kind"] = 6 if symbol["kind"] == 12 else symbol["kind"]
            symbol["container"] = stack[-1]["name"]
            stack[-1]["children"].append(symbol)
        else:
            roots.append(symbol)
        stack.append(symbol)
    return roots


def nested(entries):
    return [
        {"name": e["name"], "kind": e["kind"], "range": e["range"],
         "selectionRange": e["range"], "children": nested(e["children"])}
        for e in entries
    ]


def flat(entries, uri):
    result = []
    for e in entries:
        entry = {"name": e["name"], "kind": e["kind"], "location": {"uri": uri, "range": e["range"]}}
        if "container" in e:
            entry["containerName"] = e["container"]
        result.append(entry)
        result.extend(flat(e["children"], uri))
    return result


def main():
    documents = {}
    while True:
        message = read()
        method = message.get("method")
        if method == "initialize":
            capabilities = {"documentSymbolProvider": MODE != "--no-symbols"}
            if MODE in ("--utf-8", "--utf-16"):
                capabilities["positionEncoding"] = MODE[2:]
            write({"id": message["id"], "result": {
                "capabilities": capabilities, "serverInfo": {"name": "fake-lsp", "version": "1"}}})
        elif method == "textDocument/didOpen":
            document = message["params"]["textDocument"]
            documents[document["uri"]] = document["text"]
            write({"method": "textDocument/publishDiagnostics",
                   "params": {"uri": document["uri"], "diagnostics": []}})
        elif method == "textDocument/documentSymbol":
            uri = message["params"]["textDocument"]["uri"]
            found = symbols(documents[uri])
            result = flat(found, uri) if MODE == "--flat" else nested(found)
            write({"id": message["id"], "result": result})
        elif method == "shutdown":
            write({"id": message["id"], "result": None})
        elif method == "exit":
            sys.exit(0)


main()

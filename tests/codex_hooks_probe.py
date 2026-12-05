"""Print the hooks Codex loads from CODEX_HOME for a directory, as JSON.

Usage: codex_hooks_probe.py CODEX DIRECTORY
"""

import json
import os
import subprocess
import sys

codex, directory = sys.argv[1:3]
server = subprocess.Popen([codex, "app-server"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, text=True, env=os.environ)


def send(message):
    server.stdin.write(json.dumps(message) + "\n")
    server.stdin.flush()


def answer(id):
    for line in server.stdout:
        message = json.loads(line)
        if message.get("id") == id:
            return message["result"]
    raise SystemExit("the app server closed")


send({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "probe", "version": "0"}}})
answer(1)
send({"method": "initialized"})
send({"id": 2, "method": "hooks/list", "params": {"cwds": [directory]}})
listed = answer(2)
server.terminate()
print(json.dumps([hook for entry in listed["data"] for hook in entry["hooks"]]))

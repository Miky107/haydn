"""Run a command as a child of Codex, the way an agent's shell call runs, and print its result as JSON.

Usage: codex_exec_probe.py CODEX DIRECTORY COMMAND...
"""

import json
import os
import subprocess
import sys

codex, directory, *argv = sys.argv[1:]
server = subprocess.Popen([codex, "app-server"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, text=True, env=os.environ)


def send(message):
    server.stdin.write(json.dumps(message) + "\n")
    server.stdin.flush()


def answer(id):
    for line in server.stdout:
        message = json.loads(line)
        if message.get("id") == id:
            return message
    raise SystemExit("the app server closed")


send({"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "probe", "version": "0"}}})
answer(1)
send({"method": "initialized"})
send({"id": 2, "method": "command/exec",
      "params": {"command": argv, "cwd": directory, "sandboxPolicy": {"type": "dangerFullAccess"}}})
reply = answer(2)
server.terminate()
print(json.dumps(reply["result"]))

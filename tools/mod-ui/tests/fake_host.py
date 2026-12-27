#!/usr/bin/env python3
"""A tiny fake mod-host TCP server for tests: accepts `add <uri> <inst>`,
`remove <inst>`, `connect <a> <b>`, `disconnect <a> <b>`, `param_set <inst>
<sym> <v>`, `param_get <inst> <sym>`, `bypass <inst> <0|1>`, `remove -1`,
`bundle_add ...`; answers `resp 0`, `resp -2` (instance exists), `resp -3`
(instance non exists), `resp -205` / `resp -206`.  One request per short
connection, NUL-terminated, like the real mod-host."""
from __future__ import annotations

import socket
import threading

OK, ERR_INST_EXISTS, ERR_NO_INST, ERR_CONNECTED, ERR_NOT_CONNECTED = 0, -2, -3, -205, -206


class FakeHost:
    def __init__(self):
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self.sock.bind(("127.0.0.1", 0))
        self.port = self.sock.getsockname()[1]
        self.addr = "127.0.0.1:%d" % self.port
        self.sock.listen(16)
        self.addr_inuse = False
        self.addr_inuse = True
        self.instances = {}  # inst -> uri
        self.params = {}  # (inst, sym) -> value
        self.connections = set()
        self.ops = []
        self.lock = threading.Lock()
        self._stop = False
        self.thread = threading.Thread(target=self._serve, daemon=True)

    @property
    def address(self) -> str:
        return self.addr

    def start(self):
        self.thread.start()
        return self

    # aliases used by the tests
    def __enter__(self):
        return self.start()

    def __exit__(self, *exc):
        self.stop()

    def stop(self):
        self._stop = True
        try:
            self.sock.close()
        except OSError:
            pass

    def _serve(self):
        # like mod-host: every accepted command connection is served
        # concurrently (select), NUL terminated messages, answered in order
        import select
        self.sock.settimeout(0.2)
        clients = {}
        while not self._stop:
            rf = [self.sock] + list(clients)
            r, _, _ = select.select(rf, [], [], 0.2)
            for c in r:
                if c is self.sock:
                    try:
                        conn, _ = c.accept()
                    except OSError:
                        continue
                    conn.settimeout(0.2)
                    clients[conn] = b""
                    continue
                try:
                    d = c.recv(4096)
                except OSError:
                    d = b""
                if not d:
                    clients.pop(c, None)
                    try:
                        c.close()
                    except OSError:
                        pass
                    continue
                buf = clients[c] + d
                while b"\0" in buf:
                    raw, buf = buf.split(b"\0", 1)
                    cmd = raw.decode(errors="replace").strip()
                    reply = self.handle(cmd)
                    if reply is not None:
                        try:
                            c.sendall(reply.encode() + b"\0")
                        except OSError:
                            break
                clients[c] = buf

    def send_feedback(self, msg: str) -> None:
        """Push a message to the feedback connection (as mod-host's port+1)."""
        c = getattr(self, "_fb", None)
        if c is not None:
            try:
                c.sendall(msg.encode() + b"\0")
            except OSError:
                pass

    def handle(self, cmd: str) -> str:
        with self.lock:
            self.ops.append(cmd)
            parts = cmd.split()
            if not parts:
                return "resp -1"
            op = parts[0]
            if op == "add":
                uri, inst = parts[1], int(parts[2])
                if inst in self.instances:
                    return "resp %d" % ERR_INST_EXISTS
                self.instances[inst] = uri
                return "resp %d" % OK
            if op == "remove":
                inst = int(parts[1])
                if inst == -1:
                    for i in list(self.instances):
                        self.params = {k: v for k, v in self.params.items() if k[0] != i}
                    self.instances.clear()
                    return "resp %d" % OK
                if self.instances.pop(inst, None) is None:
                    return "resp %d" % ERR_NO_INST
                return "resp %d" % OK
            if op == "connect":
                key = (parts[1], parts[2])
                if key in self.connections:
                    return "resp %d" % ERR_CONNECTED
                self.connections.add(key)
                return "resp %d" % OK
            if op == "disconnect":
                key = (parts[1], parts[2])
                if key not in self.connections:
                    return "resp %d" % ERR_NOT_CONNECTED
                self.connections.discard(key)
                return "resp %d" % OK
            if op == "param_set":
                inst, sym, val = int(parts[1]), parts[2], float(parts[3])
                if inst not in self.instances:
                    return "resp %d" % ERR_NO_INST
                self.params[(inst, sym)] = val
                if sym == ":bypass":
                    self.params[(inst, ":bypass")] = 1.0 if val >= 0.5 else 0.0
                return "resp %d" % OK
            if op == "param_get":
                inst, sym = int(parts[1]), parts[2]
                if inst not in self.instances:
                    return "resp -3"
                return "resp 0 %f" % self.params.get((inst, sym), 0.0)
            if op == "bypass":
                inst, val = int(parts[1]), int(parts[2])
                if inst not in self.instances:
                    return "resp %d" % ERR_NO_INST
                self.params[(inst, ":bypass")] = 1.0 if val else 0.0
                return "resp %d" % OK
            if op in ("feature_enable", "state_tmpdir", "transport", "monitor_midi_program",
                      "monitor_output", "state_save", "state_load", "bundle_add", "bundle_remove",
                      "preset_load", "midi_map", "bpm", "osc_send", "monitor"):
                return "resp %d" % OK
            return "resp %d" % ERR_NO_INST

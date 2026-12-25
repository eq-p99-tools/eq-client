"""Offline tests. A simulated client publishes one complete status per tick."""

import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from control import Control, MAX_ID, Refused
from ma_agent import MAX_LINE, PROTOCOL, TOOLS, respond, serve


def packet(method, **params):
    return {"id": 4, "jsonrpc": "2.0", "method": method, "params": params}


def transcript(*messages):
    return b"".join(json.dumps(msg).encode() + b"\n" for msg in messages)


HELLO = packet("initialize", protocolVersion=PROTOCOL, capabilities={},
               clientInfo={"name": "test", "version": "1"})
READY = {"jsonrpc": "2.0", "method": "notifications/initialized"}
MOVE = {"direction": "forward", "duration_ms": 50}
ACTOR = {"spawn_id": 3, "revision": 41}


class Bridge(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.status = self.root / "status.json"
        self.inbox = self.root / "request.json"
        position = {"x": 1, "y": -1.3, "z": 0}
        self.agent = {
            "version": 1, "connection_revision": 2,
            "player": {"heading": 31.25, "position": position, "hp_percent": None},
            "nearby": [{**ACTOR, "kind": "npc", "name": "Example", "distance": 12,
                        "position": position, "extra": "PRIVATE"}],
            "target": {**ACTOR, "hp_percent": 50},
            "raw": "PRIVATE",
        }
        self.world = {"zone": "example", "admission_id": 23}
        self.doc = dict(version=1, instance="test", world=self.world, admission_id=23,
                        revision=9, control_health="ready", client_state="open",
                        last_processed_id=8, last_request=None, agent=self.agent,
                        recent_runs=[], run=None, runbook={"notes": "PRIVATE"})
        self.publish()
        self.link = Control(self.root)
        self.addCleanup(self.link.close)
        self.clock = 0
        for func, effect in [("sleep", self.tick), ("monotonic", lambda: self.clock)]:
            mock = patch("control.time." + func, side_effect=effect)
            self.addCleanup(mock.stop)
            mock.start()

    def publish(self):
        self.status.write_text(json.dumps(self.doc), encoding="utf-8")

    def tick(self, delay):
        self.clock += delay
        self.doc["revision"] += 1
        self.publish()
        if not self.inbox.exists():
            return
        request = json.loads(self.inbox.read_text(encoding="utf-8"))
        ident = request["id"]
        if ident <= self.doc["last_processed_id"]:
            return
        self.doc["last_processed_id"] = ident
        if request["op"] == "stop":
            run = request["run_id"]
            outcome = code = "stop_requested"
        else:
            run = ident + 20
            self.doc["run"] = dict(id=run, origin="agent", phase="running",
                                   expected_world=request["expected_world"], message="PRIVATE")
            outcome, code = "accepted", "start_queued"
        self.doc["last_request"] = dict(id=ident, run_id=run, outcome=outcome, code=code,
                                        message="PRIVATE")
        self.publish()

    def tool(self, tool, error=None, **args):
        msg = packet("tools/call", name=tool, arguments=args)
        result = respond(self.link, msg, True)["result"]
        self.assertNotIn("PRIVATE", json.dumps(result))
        body = result["structuredContent"]
        self.assertEqual(json.loads(result["content"][0]["text"]), body)
        self.assertEqual(result["isError"], bool(error), body)
        self.assertEqual(body.get("error"), error)
        return body

    def test_observe_move_stop_and_verified_terminal(self):
        self.tool("move", "observe_first", **MOVE)
        self.assertIsNone(self.tool("observe")["player"]["hp_percent"])
        receipt = self.tool("move", **MOVE)
        self.assertEqual(receipt, {"receipt": "accepted", "request_id": 9, "run_id": 29})
        self.assertEqual(json.loads(self.inbox.read_text()), dict(
            version=1, instance="test", id=9, op="act", observed_revision=10,
            expected_world=self.world, action={"kind": "move", **MOVE}))
        self.assertFalse(self.tool("operation", wait_ms=100)["terminal"])
        self.tool("stop", "not_active_owner", run_id=9)
        self.assertEqual(self.tool("stop", run_id=29)["receipt"], "stop_requested")
        self.assertEqual(json.loads(self.inbox.read_text()), dict(
            version=1, instance="test", id=10, op="stop", run_id=29))
        self.doc["run"]["phase"] = "stopped"
        self.publish()
        self.assertEqual(self.tool("operation")["phase"], "stopped")
        self.tool("stop", "not_active_owner", run_id=29)
        self.tool("face", "observe_first", heading=1)
        self.tool("observe")
        self.assertEqual(self.tool("face", heading=511)["request_id"], 11)
        self.assertEqual(json.loads(self.inbox.read_text())["action"], {"kind": "face", "heading": 511})

    def test_target_and_approach_pin_both_actor_identifiers(self):
        self.tool("observe")
        self.tool("target", "actor_changed", spawn_id=4, revision=41)
        self.tool("target", **ACTOR)
        self.assertEqual(json.loads(self.inbox.read_text())["action"], {"kind": "target", **ACTOR})
        self.doc["run"]["phase"] = "completed"
        self.publish()
        self.tool("observe")
        self.tool("approach", distance=7, duration_ms=1)
        self.assertEqual(json.loads(self.inbox.read_text())["action"],
                         dict(kind="approach", distance=7, duration_ms=1, **ACTOR))
        self.doc["run"]["phase"] = "following"
        self.publish()
        self.assertFalse(self.tool("operation")["terminal"])

    def test_replacement_after_observe_and_same_zone_readmission(self):
        self.tool("observe")
        self.agent["nearby"][0]["revision"] += 1
        self.agent["target"]["revision"] += 1
        self.tool("target", "actor_changed", **ACTOR)
        self.tool("approach", "target_changed", distance=1, duration_ms=500)
        self.world["admission_id"] = self.doc["admission_id"] = 24
        self.tool("move", "world_changed", **MOVE)
        self.doc["instance"] = "replacement"
        self.publish()
        self.tool("observe", "instance_changed")
        self.assertFalse(self.inbox.exists())

    def test_reconnect_cannot_reuse_admission_id_or_actor(self):
        self.tool("observe")
        self.agent["connection_revision"] += 1
        self.tool("target", "world_changed", **ACTOR)
        self.assertFalse(self.inbox.exists())

    def test_no_opt_in_stale_status_or_unknown_target(self):
        self.agent["target"] = None
        self.publish()
        self.tool("observe")
        self.tool("approach", "target_required", distance=1, duration_ms=500)
        with patch("control.time.sleep", side_effect=lambda _: setattr(self, "clock", self.clock + 3)):
            self.tool("move", "stale_status", **MOVE)
        self.doc["agent"] = None
        self.publish()
        self.tool("observe", "agent_unavailable")
        self.tool("move", "observe_first", **MOVE)
        self.assertFalse(self.inbox.exists())

    def test_late_receipt_blocks_all_writes_without_retry(self):
        self.tool("observe")
        with patch("control.time.sleep", side_effect=self.freeze_after_first_tick):
            self.tool("move", "receipt_unconfirmed", **MOVE)
        first = self.inbox.read_bytes()
        self.tool("observe")
        self.tool("move", "check_pending_receipt", **MOVE)
        self.tool("stop", "check_pending_receipt", run_id=29)
        self.assertEqual(self.inbox.read_bytes(), first)
        self.assertEqual(self.tool("operation")["receipt"], "accepted")
        self.assertEqual(self.tool("operation")["phase"], "running")
        self.assertEqual(self.inbox.read_bytes(), first)

    def freeze_after_first_tick(self, delay):
        if self.inbox.exists():
            self.clock += 3
        else:
            self.tick(delay)

    def test_wrong_or_rejected_receipt_does_not_grant_control(self):
        def reply(delay):
            self.tick(delay)
            if self.doc["last_request"]:
                self.doc["last_request"].update(outcome="rejected", code="cursor_item", run_id=None)
                self.publish()
        self.tool("observe")
        with patch("control.time.sleep", side_effect=reply):
            self.tool("target", "cursor_item", **ACTOR)
        self.tool("operation", "no_owned_run")
        self.tool("stop", "not_active_owner", run_id=29)
        self.tool("observe")
        with patch("control.time.sleep", side_effect=self.changed_receipt):
            self.tool("move", "receipt_mismatch", **MOVE)
        self.assertIsNone(self.link.run_id)

    def changed_receipt(self, delay):
        self.tick(delay)
        self.doc["last_request"]["id"] -= 1
        self.publish()

    def test_controls_are_exclusive_and_no_one_elses_run_can_be_stopped(self):
        with self.assertRaisesRegex(Refused, "writer_busy"):
            Control(self.root)
        self.tool("observe")
        self.tool("move", **MOVE)
        self.doc["run"]["phase"] = "failed"
        self.doc["recent_runs"].append(self.doc["run"])
        self.doc["run"] = dict(id=30, origin="other", phase="running")
        self.publish()
        self.tool("stop", "not_active_owner", run_id=30)
        self.tool("stop", "not_active_owner", run_id=29)
        self.assertEqual(self.tool("operation")["phase"], "failed")
        self.assertEqual(json.loads(self.inbox.read_text())["id"], 9)

    def test_racing_writer_cannot_grant_control_even_with_same_request_id(self):
        def compete(delay):
            self.tick(delay)
            if self.inbox.exists():
                request = json.loads(self.inbox.read_bytes())
                request["action"]["heading"] = 1
                self.inbox.write_text(json.dumps(request), encoding="utf-8")
        self.tool("observe")
        with patch("control.time.sleep", side_effect=compete):
            self.tool("face", "receipt_mismatch", heading=0)
        self.assertIsNone(self.link.run_id)
        self.tool("stop", "check_pending_receipt", run_id=29)

    def test_status_unavailable_or_regressing_while_attached(self):
        self.tool("observe")
        self.status.unlink()
        self.tool("face", "control_unavailable", heading=0)
        self.doc["revision"] -= 1
        self.publish()
        self.tool("observe", "status_regressed")
        self.assertFalse(self.inbox.exists())

    def test_pending_inbox_and_bad_status(self):
        self.tool("observe")
        self.inbox.write_text(json.dumps(dict(id=15, instance="another")), encoding="utf-8")
        with patch("control.time.sleep", side_effect=self.advance_only):
            self.tool("face", "inbox_busy", heading=0)
        self.status.write_bytes(b"x" * (200 * 1024 + 1))
        self.tool("observe", "file_too_large")
        self.status.write_bytes(b"not json")
        self.tool("observe", "invalid_file")
        self.doc["client_state"] = "closed"
        self.publish()
        self.tool("observe", "client_unavailable")
        self.assertEqual(json.loads(self.inbox.read_text())["id"], 15)

    def advance_only(self, delay):
        self.clock += delay
        self.doc["revision"] += 1
        self.publish()

    def test_invalid_arguments_never_write(self):
        self.tool("observe")
        for name, args in [
            ("move", dict(direction="forward", duration_ms=True)),
            ("move", dict(direction="back", duration_ms=5001)),
            ("move", dict(direction="jump", duration_ms=1)),
            ("move", dict(**MOVE, source="quit()")),
            ("target", dict(spawn_id=65536, revision=1)),
            ("target", dict(spawn_id=1, revision=MAX_ID + 1)),
            ("approach", dict(duration_ms=1, distance=0)),
            ("face", dict(heading=512)), ("face", dict(heading=1.0)),
            ("operation", dict(wait_ms=1001)), ("observe", dict(path="other")),
        ]:
            self.tool(name, "invalid_arguments", **args)
        self.assertFalse(self.inbox.exists())

    def test_real_stdio_server_handshake_with_an_offline_status(self):
        self.link.close()
        process = subprocess.run(
            [sys.executable, "-B", str(Path(__file__).with_name("ma_agent.py")), "--control", str(self.root)],
            input=transcript(HELLO, READY, packet("ping"), packet("tools/list"),
                             packet("tools/call", name="observe")),
            capture_output=True, check=True, timeout=10)
        self.assertEqual(process.stderr, b"")
        self.assertNotIn(b"PRIVATE", process.stdout)
        init, pong, tools, view = [json.loads(line)["result"] for line in process.stdout.splitlines()]
        self.assertEqual(init["protocolVersion"], PROTOCOL)
        self.assertEqual(pong, {})
        self.assertEqual({t["name"] for t in tools["tools"]}, TOOLS.keys())
        self.assertEqual(view["structuredContent"]["world"], self.world)

    def test_malformed_frames_cannot_invoke_tools(self):
        early = packet("tools/call", name="observe")
        notify = packet("tools/call", name="move", arguments=MOVE)
        del notify["id"]
        source = io.BytesIO(b"x" * (MAX_LINE + 12) + b"\n{\n" + transcript(
            early, HELLO, READY, notify, packet("tools/call", name="script"), packet("bad")))
        dest = io.BytesIO()
        serve(self.link, source, dest)
        self.assertEqual([json.loads(line)["error"]["code"] for line in dest.getvalue().splitlines()
                          if "error" in json.loads(line)],
                         [-32600, -32700, -32600, -32602, -32601])
        self.assertFalse(self.inbox.exists())


if __name__ == "__main__":
    unittest.main()

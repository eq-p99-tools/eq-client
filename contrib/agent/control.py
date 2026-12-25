"""The one MA control directory attached to this process. No script source."""

import json
import math
import os
from pathlib import Path
import re
import stat
import tempfile
import time

MAX_ID = 2**64 - 1
TERMINAL = {"failed", "completed", "stopped"}
ACTIVE = {"queued", "running", "waiting_for_input", "pausing", "paused", "following"}
TIMEOUT = 2.0


class Refused(Exception):
    """A fixed, public error code. Never pass through file contents or paths."""


def require(condition, code="invalid_status"):
    if not condition:
        raise Refused(code)


def integer(value, low=1, high=MAX_ID):
    return type(value) is int and low <= value <= high


def checked_file(path, directory=False):
    info = path.lstat()
    ordinary = stat.S_ISDIR if directory else stat.S_ISREG
    require(ordinary(info.st_mode) and not (
        getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    ), "unsafe_path")
    return info


def read_object(path, limit):
    checked_file(path)
    with path.open("rb") as stream:
        data = stream.read(limit + 1)
    require(len(data) <= limit, "file_too_large")
    try:
        result = json.loads(data.decode("utf-8"))
    except (ValueError, RecursionError):
        raise Refused("invalid_file") from None
    require(isinstance(result, dict), "invalid_file")
    return result


def world_of(status):
    world = status.get("world")
    if world is None:
        return None
    require(isinstance(world, dict))
    admission, zone = world.get("admission_id"), world.get("zone")
    require(integer(admission) and admission == status.get("admission_id"))
    require(isinstance(zone, str) and zone.isprintable() and 0 < len(zone) <= 128)
    return {"zone": zone, "admission_id": admission}


def number(value):
    require(type(value) in (int, float) and -1e40 < value < 1e40 and math.isfinite(value))
    return value


def health(obj):
    hp = obj.get("hp_percent")
    require(hp is None or integer(hp, 0, 100))
    return hp


def actor(obj):
    require(isinstance(obj, dict) and integer(obj.get("spawn_id"), 1, 65535)
            and integer(obj.get("revision")))
    return {"spawn_id": obj["spawn_id"], "revision": obj["revision"]}


def nearby(obj):
    result = actor(obj)
    for field in ("name", "kind"):
        text = obj.get(field)
        require(isinstance(text, str) and len(text) <= 128 and text.isprintable())
        result[field] = text
    result["distance"] = number(obj.get("distance"))
    require(isinstance(obj.get("position"), dict))
    result["position"] = {k: number(obj["position"].get(k)) for k in ("x", "y", "z")}
    return result


def observation(status):
    agent = status.get("agent")
    world = world_of(status)
    require(world and isinstance(agent, dict) and agent.get("version") == 1, "agent_unavailable")
    player, target = agent.get("player"), agent.get("target")
    require(isinstance(player, dict) and isinstance(player.get("position"), dict))
    actors = agent.get("nearby")
    require(isinstance(actors, list) and len(actors) <= 12)
    require(integer(agent.get("connection_revision"), 0))
    return {
        "revision": status["revision"], "connection_revision": agent["connection_revision"],
        "world": world,
        "player": {
            "position": {k: number(player["position"].get(k)) for k in ("x", "y", "z")},
            "heading": number(player.get("heading")), "hp_percent": health(player),
        },
        "target": None if target is None else {**actor(target), "hp_percent": health(target)},
        "nearby": [nearby(item) for item in actors],
    }


def lock_writer(file):
    """Cooperative OS lock released on exit, including on a crash."""
    try:
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(file.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        raise Refused("writer_busy") from None


class Control:
    """One serial caller and one owned run. Unconfirmed writes block new writes."""

    def __init__(self, root: Path):
        self.root = root
        self.directory = checked_file(root, directory=True)
        self.inbox = root / "request.json"
        self.instance = self.pending = self.run_id = self.seen = None
        self.revision = self.last_id = 0
        lock = root / "agent.lock"
        try:
            checked_file(lock)
        except FileNotFoundError:
            pass
        self.file = lock.open("a+b")
        try:
            self.file.seek(0)
            lock_writer(self.file)
            self.instance = self.status()["instance"]
        except Exception:
            self.close()
            raise

    def close(self):
        self.file.close()

    def status(self):
        require(os.path.samestat(self.directory, checked_file(self.root, True))
                and os.path.samestat(os.fstat(self.file.fileno()), checked_file(self.root / "agent.lock")),
                "directory_changed")
        doc = read_object(self.root / "status.json", 200 * 1024)
        instance = doc.get("instance")
        require(isinstance(instance, str) and re.fullmatch(r"[\w-]{1,64}", instance, re.ASCII))
        require(self.instance is None or instance == self.instance, "instance_changed")
        require(doc.get("version") == 1 and doc.get("client_state") == "open", "client_unavailable")
        require(integer(doc.get("revision"), self.revision) and
                integer(doc.get("last_processed_id"), self.last_id), "status_regressed")
        self.revision, self.last_id = doc["revision"], doc["last_processed_id"]
        return doc

    def wait(self, predicate, seconds=TIMEOUT):
        finish = time.monotonic() + seconds
        while True:
            doc = self.status()
            if predicate(doc):
                return doc
            remaining = finish - time.monotonic()
            if remaining <= 0:
                return None
            time.sleep(min(remaining, 0.025))

    def publish(self, status, **request):
        require(self.last_id < MAX_ID, "request_ids_exhausted")
        require(status.get("control_health") == "ready", "control_unavailable")
        try:
            previous = read_object(self.inbox, 256 * 1024)
        except FileNotFoundError:
            previous = None
        if previous is not None:
            require(previous.get("instance") == self.instance and previous.get("id") == self.last_id,
                    "inbox_busy")
        request.update(version=1, instance=self.instance, id=self.last_id + 1)
        stream = tempfile.NamedTemporaryFile(dir=self.root, delete=False)
        path = Path(stream.name)
        try:
            with stream:
                stream.write(json.dumps(request, allow_nan=False).encode())
            path.replace(self.inbox)
        finally:
            path.unlink(missing_ok=True)
        self.pending = request
        return self.receipt()

    def receipt(self):
        request = self.pending
        ident = request["id"]
        doc = self.wait(lambda s: s["last_processed_id"] >= ident)
        require(doc, "receipt_unconfirmed")
        reply = doc.get("last_request")
        require(isinstance(reply, dict) and self.last_id == ident and reply.get("id") == ident
                and read_object(self.inbox, 256 * 1024) == request, "receipt_mismatch")
        if reply.get("outcome") == "rejected":
            self.pending = None
            code = reply.get("code")
            require(isinstance(code, str) and re.fullmatch("[a-z0-9_]{1,64}", code))
            raise Refused(code)
        run = reply.get("run_id")
        require(integer(run), "receipt_mismatch")
        if request["op"] == "act":
            require(reply.get("outcome") == "accepted" and reply.get("code") == "start_queued"
                    and self.find(doc, run).get("expected_world") == request["expected_world"],
                    "receipt_mismatch")
            self.run_id = run
        else:
            require(reply.get("outcome") == "stop_requested" and run == self.run_id,
                    "receipt_mismatch")
        self.pending = None
        return {"request_id": ident, "run_id": run, "receipt": reply["outcome"]}

    @staticmethod
    def find(doc, run_id):
        for run in [doc.get("run"), *doc.get("recent_runs", [])]:
            if isinstance(run, dict) and run.get("id") == run_id and run.get("origin") == "agent":
                return run
        raise Refused("run_unavailable")

    def operation(self, wait_ms=0):
        if self.pending:
            return self.receipt()
        require(self.run_id, "no_owned_run")
        def finished(doc):
            return self.find(doc, self.run_id).get("phase") in TERMINAL
        doc = self.wait(finished, wait_ms / 1000) if wait_ms else None
        run = self.find(doc or self.status(), self.run_id)
        phase = run.get("phase")
        require(phase in TERMINAL | ACTIVE)
        return {"run_id": self.run_id, "phase": phase, "terminal": phase in TERMINAL,
                "scope_refused": run.get("scope_refused") is True}

    def call(self, name, args):
        if name == "observe":
            self.seen = None
            self.seen = observation(self.status())
            return self.seen
        if name == "operation":
            return self.operation(**args)
        require(not self.pending, "check_pending_receipt")
        if name == "stop":
            status = self.status()
            run = status.get("run")
            require(args["run_id"] == self.run_id and isinstance(run, dict)
                    and run.get("origin") == "agent" and run.get("id") == self.run_id
                    and run.get("phase") in ACTIVE, "not_active_owner")
            return self.publish(status, op="stop", run_id=self.run_id)

        require(self.seen, "observe_first")
        previous = self.status()["revision"]
        status = self.wait(lambda doc: doc["revision"] > previous)
        require(status, "stale_status")
        current = observation(status)
        require(current["world"] == self.seen["world"] and
                current["connection_revision"] == self.seen["connection_revision"], "world_changed")
        if name == "target":
            for view in (self.seen, current):
                require(any(actor(item) == args for item in view["nearby"]), "actor_changed")
        if name == "approach":
            for view in (self.seen, current):
                require(view["target"], "target_required")
            require(actor(self.seen["target"]) == actor(current["target"]), "target_changed")
            args = {**args, **actor(current["target"])}
        self.seen = None
        return self.publish(status, op="act", action={"kind": name, **args},
                            expected_world=current["world"], observed_revision=current["revision"])

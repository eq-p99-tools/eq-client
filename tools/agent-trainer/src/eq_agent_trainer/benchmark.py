"""Real hardware latency benchmark for `TacticalPolicyNet` and MessagePack loopback IPC.

Reports exact CPU/GPU hardware, PyTorch/CUDA versions, and `p50` / `p95` / `p99` latencies
split into the four required components (docs/agent-training-spec.md Section 1):
1. Serialization / deserialization (MessagePack `TickBatch` + `ActionBatch`)
2. Loopback TCP transport (`127.0.0.1`, `TCP_NODELAY`)
3. Python featurization + GPU model forward pass (plus pure GPU BF16 forward pass)
4. End-to-end decision latency (`TickBatch` -> TCP -> featurize + GPU forward -> `ActionBatch`)
"""

from __future__ import annotations

import argparse
import json
import platform
import socket
import threading
import time
from dataclasses import asdict, dataclass

import numpy as np
import torch
from torch import Tensor

from eq_agent_trainer.constants import ABILITY_SLOTS, OBS_SCHEMA_VERSION, PROTOCOL_VERSION
from eq_agent_trainer.contract import (
    AbilityState,
    ActionBatch,
    ActorObs,
    AgentActionReply,
    AgentIntent,
    AgentObservation,
    AgentStepInput,
    CampFilter,
    CombatIntent,
    ConColorValue,
    GoalDirective,
    GroupMemberObs,
    LocomotionIntent,
    NavHintObs,
    SelfObs,
    TickBatch,
    decode_msgpack,
    encode_msgpack,
    pack_length_prefixed,
    read_length_prefixed,
)
from eq_agent_trainer.featurizer import (
    compute_action_masks,
    decode_actions_to_intent,
    featurize_observation,
    target_ptr_changes_target,
)
from eq_agent_trainer.model import TacticalPolicyNet, masked_logits

DEFAULT_BATCH_SIZES: tuple[int, ...] = (1, 6, 32, 64, 128)


@dataclass(frozen=True, slots=True)
class PercentilesMs:
    """Latency percentiles in milliseconds."""

    p50_ms: float
    p95_ms: float
    p99_ms: float


@dataclass(frozen=True, slots=True)
class BatchLatencyResult:
    """Split latency measurements for one batch size `B`."""

    batch_size: int
    serialization: PercentilesMs
    loopback_tcp: PercentilesMs
    gpu_forward_only: PercentilesMs
    featurize_plus_inference: PercentilesMs
    end_to_end: PercentilesMs


@dataclass(frozen=True, slots=True)
class BenchmarkReport:
    """Full hardware-annotated benchmark report."""

    platform: str
    python_version: str
    torch_version: str
    cuda_version: str | None
    device_name: str
    compute_capability: tuple[int, int] | None
    dtype: str
    parameter_count: int
    iterations: int
    results: tuple[BatchLatencyResult, ...]


def _percentiles(samples_ms: list[float]) -> PercentilesMs:
    arr = np.asarray(samples_ms, dtype=np.float64)
    p50, p95, p99 = np.percentile(arr, [50.0, 95.0, 99.0])
    return PercentilesMs(
        p50_ms=round(float(p50), 3),
        p95_ms=round(float(p95), 3),
        p99_ms=round(float(p99), 3),
    )


def _make_benchmark_obs(agent_id: int) -> AgentObservation:
    """Build a realistic populated 6-actor + 3-group observation for latency measurement."""
    nearby = tuple(
        ActorObs(
            spawn_id=200 + i,
            revision=1,
            kind="Npc",
            name="",
            level=15,
            con_known=True,
            con_color=ConColorValue("Blue"),
            hostility="Hostile",
            attackable=True,
            goal_authorized=True,
            hp_pct=80 - i * 5,
            pos=(10.0 + i * 3.0, 20.0 + i * 2.0, 0.0),
            vel=(-1.0, 0.5, 0.0),
            heading=128.0,
            body_radius=4.0,
            in_melee_range=(i == 0),
            melee_reach=14.0,
            distance=8.0 + i * 4.0,
            rel_bearing=0.1 * i,
            target_facing_rel=0.2,
            posture="Standing",
            is_group_member=False,
            is_hitting_me=(i == 0),
            hitting_group_member=None,
        )
        for i in range(6)
    )
    group = tuple(
        GroupMemberObs(
            roster_index=i,
            name="",
            spawn_id=100 + i,
            revision=1,
            class_id=1 + i,
            hp_pct=90,
            pos=(12.0 + i * 2.0, 18.0, 0.0),
            distance=5.0 + i,
            is_leader=(i == 0),
        )
        for i in range(3)
    )
    abilities = tuple(
        AbilityState(ability=name, has_skill=(i < 4), ready=(i < 2), remaining_ms=0)
        for i, name in enumerate(ABILITY_SLOTS)
    )
    return AgentObservation(
        schema_version=OBS_SCHEMA_VERSION,
        tick_ms=10_000 + agent_id * 100,
        admission_id=1,
        zone="arena",
        goal=GoalDirective(
            kind="HoldCamp",
            x=10.0,
            y=20.0,
            z=0.0,
            radius=40.0,
            role="MainTank",
            camp_filter=CampFilter(allow_neutral=False),
        ),
        goal_has_live_target=True,
        self_state=SelfObs(
            spawn_id=100 + agent_id,
            level=15,
            class_id=1,
            pos=(10.0, 20.0, 0.0),
            vel=(2.0, 1.0, 0.0),
            heading=64.0,
            posture="Standing",
            stunned=False,
            unconscious=False,
            stuck=False,
            hp_pct=92,
            hp_cur=460,
            hp_max=500,
            endurance_pct=95,
            auto_attack_on=True,
            abilities=abilities,
            buff_ids=(),
        ),
        target=nearby[0],
        nearby=nearby,
        group=group,
        pending_invite=None,
        nav_hint=NavHintObs(
            navmesh_ready=True,
            target_reachable=True,
            target_los=True,
            clearance_rays=(50.0, 40.0, 30.0, 25.0, 50.0, 50.0, 35.0, 45.0),
        ),
        events=(),
        action_outcomes=(),
    )


def _make_tick_batch(batch_size: int) -> TickBatch:
    steps = tuple(
        AgentStepInput(
            agent_id=i,
            session_id=1000 + i,
            control_epoch=1,
            episode_id=1,
            tick_id=42,
            episode_reset=False,
            recurrent_reset=False,
            prev_tick_fallback=False,
            obs=_make_benchmark_obs(i),
        )
        for i in range(batch_size)
    )
    return TickBatch(
        protocol_version=PROTOCOL_VERSION,
        schema_version=OBS_SCHEMA_VERSION,
        batch_tick_id=42,
        steps=steps,
    )


def _make_dummy_action_batch(batch_size: int) -> ActionBatch:
    replies = tuple(
        AgentActionReply(
            agent_id=i,
            session_id=1000 + i,
            control_epoch=1,
            tick_id=42,
            policy_version=1,
            intent=AgentIntent(
                locomotion=LocomotionIntent(kind="Steer", forward=0.5, strafe=0.0, turn=0.1),
                combat=CombatIntent(auto_attack=True, ability="Kick"),
                social=(),
            ),
        )
        for i in range(batch_size)
    )
    return ActionBatch(
        protocol_version=PROTOCOL_VERSION,
        schema_version=OBS_SCHEMA_VERSION,
        batch_tick_id=42,
        actions=replies,
    )


@torch.inference_mode()
def _featurize_and_infer(
    model: TacticalPolicyNet,
    tick_batch: TickBatch,
    h_in: Tensor,
    device: torch.device,
    infer_dtype: torch.dtype,
) -> tuple[ActionBatch, Tensor]:
    feats = [featurize_observation(step.obs) for step in tick_batch.steps]
    self_t = torch.from_numpy(np.stack([f.self_vec for f in feats])).to(
        device=device, dtype=infer_dtype, non_blocking=True
    )
    ent_t = torch.from_numpy(np.stack([f.entities for f in feats])).to(
        device=device, dtype=infer_dtype, non_blocking=True
    )
    ent_m = torch.from_numpy(np.stack([f.entity_mask for f in feats])).to(device, non_blocking=True)
    grp_t = torch.from_numpy(np.stack([f.group for f in feats])).to(
        device=device, dtype=infer_dtype, non_blocking=True
    )
    grp_m = torch.from_numpy(np.stack([f.group_mask for f in feats])).to(device, non_blocking=True)

    loco_m = torch.from_numpy(np.stack([f.masks.locomotion_mode for f in feats])).to(device)
    ptr_m = torch.from_numpy(np.stack([f.masks.target_ptr for f in feats])).to(device)
    pos_m = torch.from_numpy(np.stack([f.masks.posture for f in feats])).to(device)

    out, h_out = model.forward_step(self_t, ent_t, ent_m, grp_t, grp_m, h_in)

    loco_idx = masked_logits(out.locomotion_logits, loco_m).argmax(dim=-1).cpu().tolist()
    ptr_idx = masked_logits(out.target_logits, ptr_m).argmax(dim=-1).cpu().tolist()
    pos_idx = masked_logits(out.posture_logits, pos_m).argmax(dim=-1).cpu().tolist()
    steer_np = out.steer_mean.float().cpu().numpy()

    atk_logits_cpu = out.auto_attack_logits.float().cpu().numpy()
    ab_logits_cpu = out.ability_logits.float().cpu().numpy()

    replies: list[AgentActionReply] = []
    for i, (step, feat) in enumerate(zip(tick_batch.steps, feats, strict=True)):
        t_changed = target_ptr_changes_target(step.obs, ptr_idx[i], feat.ordered_entities)
        masks = (
            compute_action_masks(
                step.obs, feat.ordered_entities, feat.ordered_group, target_changed=True
            )
            if t_changed
            else feat.masks
        )
        atk_scores = np.where(masks.auto_attack, atk_logits_cpu[i], -1e9)
        ab_scores = np.where(masks.ability, ab_logits_cpu[i], -1e9)
        intent = decode_actions_to_intent(
            step.obs,
            feat.ordered_entities,
            feat.ordered_group,
            locomotion_mode=loco_idx[i],
            steer=(float(steer_np[i, 0]), float(steer_np[i, 1]), float(steer_np[i, 2])),
            target_ptr=ptr_idx[i],
            auto_attack=int(np.argmax(atk_scores)),
            ability=int(np.argmax(ab_scores)),
            posture=pos_idx[i],
        )
        replies.append(
            AgentActionReply(
                agent_id=step.agent_id,
                session_id=step.session_id,
                control_epoch=step.control_epoch,
                tick_id=step.tick_id,
                policy_version=1,
                intent=intent,
            )
        )

    return (
        ActionBatch(
            protocol_version=PROTOCOL_VERSION,
            schema_version=OBS_SCHEMA_VERSION,
            batch_tick_id=tick_batch.batch_tick_id,
            actions=tuple(replies),
        ),
        h_out,
    )


def _measure_loopback_tcp(
    req_frame: bytes, rep_frame: bytes, warmup: int, iters: int
) -> list[float]:
    """Measure raw length-prefixed TCP loopback (`127.0.0.1`, `TCP_NODELAY`) round-trip latency."""
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    port = srv.getsockname()[1]
    srv.listen(1)

    def _echo_worker() -> None:
        conn, _ = srv.accept()
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        rfile = conn.makefile("rb")
        try:
            for _ in range(warmup + iters):
                payload = read_length_prefixed(rfile)
                if payload is None:
                    break
                conn.sendall(rep_frame)
        finally:
            rfile.close()
            conn.close()
            srv.close()

    t = threading.Thread(target=_echo_worker, daemon=True)
    t.start()

    cli = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    cli.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    cli.connect(("127.0.0.1", port))
    rfile = cli.makefile("rb")
    samples: list[float] = []
    try:
        for i in range(warmup + iters):
            t0 = time.perf_counter()
            cli.sendall(req_frame)
            _ = read_length_prefixed(rfile)
            dt_ms = (time.perf_counter() - t0) * 1000.0
            if i >= warmup:
                samples.append(dt_ms)
    finally:
        rfile.close()
        cli.close()
        t.join(timeout=5.0)
    return samples


def _measure_end_to_end(
    model: TacticalPolicyNet,
    tick_batch: TickBatch,
    device: torch.device,
    infer_dtype: torch.dtype,
    warmup: int,
    iters: int,
) -> list[float]:
    """Measure full client->TCP->decode->featurize->GPU->encode->TCP->decode latency."""
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 0))
    port = srv.getsockname()[1]
    srv.listen(1)

    def _server_worker() -> None:
        conn, _ = srv.accept()
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        rfile = conn.makefile("rb")
        h = model.initial_hidden(len(tick_batch.steps), device=device, dtype=infer_dtype)
        try:
            for _ in range(warmup + iters):
                payload = read_length_prefixed(rfile)
                if payload is None:
                    break
                tb = TickBatch.from_wire(decode_msgpack(payload))
                ab, h = _featurize_and_infer(model, tb, h, device, infer_dtype)
                conn.sendall(pack_length_prefixed(encode_msgpack(ab)))
        finally:
            rfile.close()
            conn.close()
            srv.close()

    t = threading.Thread(target=_server_worker, daemon=True)
    t.start()

    cli = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    cli.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    cli.connect(("127.0.0.1", port))
    rfile = cli.makefile("rb")
    samples: list[float] = []
    try:
        for i in range(warmup + iters):
            t0 = time.perf_counter()
            cli.sendall(pack_length_prefixed(encode_msgpack(tick_batch)))
            reply_bytes = read_length_prefixed(rfile)
            assert reply_bytes is not None
            _ = ActionBatch.from_wire(decode_msgpack(reply_bytes))
            dt_ms = (time.perf_counter() - t0) * 1000.0
            if i >= warmup:
                samples.append(dt_ms)
    finally:
        rfile.close()
        cli.close()
        t.join(timeout=10.0)
    return samples


@torch.inference_mode()
def run_benchmark(
    *,
    batch_sizes: tuple[int, ...] = DEFAULT_BATCH_SIZES,
    warmup: int = 20,
    iters: int = 100,
    device_str: str = "cuda",
) -> BenchmarkReport:
    """Run the 4-component latency benchmark across `batch_sizes`."""
    use_cuda = device_str == "cuda" and torch.cuda.is_available()
    device = torch.device("cuda", 0) if use_cuda else torch.device("cpu")
    use_bf16 = use_cuda and bool(torch.cuda.is_bf16_supported())
    infer_dtype = torch.bfloat16 if use_bf16 else torch.float32

    model = TacticalPolicyNet().to(device=device, dtype=infer_dtype).eval()
    if use_cuda:
        model.gru.flatten_parameters()
    results: list[BatchLatencyResult] = []

    for bsz in batch_sizes:
        tick_batch = _make_tick_batch(bsz)
        action_batch = _make_dummy_action_batch(bsz)

        # 1. Serialization / deserialization (TickBatch encode+decode + ActionBatch encode+decode)
        ser_samples: list[float] = []
        for i in range(warmup + iters):
            t0 = time.perf_counter()
            tb_bytes = encode_msgpack(tick_batch)
            _ = TickBatch.from_wire(decode_msgpack(tb_bytes))
            ab_bytes = encode_msgpack(action_batch)
            _ = ActionBatch.from_wire(decode_msgpack(ab_bytes))
            dt_ms = (time.perf_counter() - t0) * 1000.0
            if i >= warmup:
                ser_samples.append(dt_ms)

        # 2. Loopback TCP transport (127.0.0.1, TCP_NODELAY)
        req_frame = pack_length_prefixed(encode_msgpack(tick_batch))
        rep_frame = pack_length_prefixed(encode_msgpack(action_batch))
        tcp_samples = _measure_loopback_tcp(req_frame, rep_frame, warmup, iters)

        # 3a. Pure GPU BF16 forward pass (on pre-resident tensors)
        feats = [featurize_observation(step.obs) for step in tick_batch.steps]
        self_t = torch.from_numpy(np.stack([f.self_vec for f in feats])).to(
            device=device, dtype=infer_dtype
        )
        ent_t = torch.from_numpy(np.stack([f.entities for f in feats])).to(
            device=device, dtype=infer_dtype
        )
        ent_m = torch.from_numpy(np.stack([f.entity_mask for f in feats])).to(device)
        grp_t = torch.from_numpy(np.stack([f.group for f in feats])).to(
            device=device, dtype=infer_dtype
        )
        grp_m = torch.from_numpy(np.stack([f.group_mask for f in feats])).to(device)
        h = model.initial_hidden(bsz, device=device, dtype=infer_dtype)

        gpu_samples: list[float] = []
        for i in range(warmup + iters):
            if use_cuda:
                torch.cuda.synchronize(device)
            t0 = time.perf_counter()
            _, h = model.forward_step(self_t, ent_t, ent_m, grp_t, grp_m, h)
            if use_cuda:
                torch.cuda.synchronize(device)
            dt_ms = (time.perf_counter() - t0) * 1000.0
            if i >= warmup:
                gpu_samples.append(dt_ms)

        # 3b. Python featurization + GPU inference + post-target barrier decode
        h = model.initial_hidden(bsz, device=device, dtype=infer_dtype)
        feat_inf_samples: list[float] = []
        for i in range(warmup + iters):
            t0 = time.perf_counter()
            _, h = _featurize_and_infer(model, tick_batch, h, device, infer_dtype)
            if use_cuda:
                torch.cuda.synchronize(device)
            dt_ms = (time.perf_counter() - t0) * 1000.0
            if i >= warmup:
                feat_inf_samples.append(dt_ms)

        # 4. End-to-end decision latency over loopback TCP
        e2e_samples = _measure_end_to_end(model, tick_batch, device, infer_dtype, warmup, iters)

        results.append(
            BatchLatencyResult(
                batch_size=bsz,
                serialization=_percentiles(ser_samples),
                loopback_tcp=_percentiles(tcp_samples),
                gpu_forward_only=_percentiles(gpu_samples),
                featurize_plus_inference=_percentiles(feat_inf_samples),
                end_to_end=_percentiles(e2e_samples),
            )
        )

    return BenchmarkReport(
        platform=platform.platform(),
        python_version=platform.python_version(),
        torch_version=torch.__version__,
        cuda_version=torch.version.cuda,
        device_name=torch.cuda.get_device_name(device) if use_cuda else "CPU",
        compute_capability=torch.cuda.get_device_capability(device) if use_cuda else None,
        dtype="bfloat16" if use_bf16 else "float32",
        parameter_count=model.parameter_count(),
        iterations=iters,
        results=tuple(results),
    )


def format_markdown_table(report: BenchmarkReport) -> str:
    """Format benchmark report as a Markdown summary table."""
    lines = [
        f"Hardware: {report.device_name} (cap={report.compute_capability}), "
        f"PyTorch {report.torch_version}, CUDA {report.cuda_version}, "
        f"dtype={report.dtype}, params={report.parameter_count:,}",
        "",
        "| B | Ser/Deser p50/p95/p99 (ms) | Loopback TCP p50/p95/p99 (ms) "
        "| GPU Forward p50/p95/p99 (ms) | Featurize+Infer p50/p95/p99 (ms) "
        "| End-to-End p50/p95/p99 (ms) |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for r in report.results:

        def fmt(p: PercentilesMs) -> str:
            return f"{p.p50_ms:.2f} / {p.p95_ms:.2f} / {p.p99_ms:.2f}"

        lines.append(
            f"| {r.batch_size} | {fmt(r.serialization)} | {fmt(r.loopback_tcp)} "
            f"| {fmt(r.gpu_forward_only)} | {fmt(r.featurize_plus_inference)} "
            f"| {fmt(r.end_to_end)} |"
        )
    return "\n".join(lines)


def main() -> None:
    parser = argparse.ArgumentParser(description="Benchmark TacticalPolicyNet latency.")
    parser.add_argument("--iters", type=int, default=100)
    parser.add_argument("--warmup", type=int, default=20)
    parser.add_argument("--device", choices=["cuda", "cpu"], default="cuda")
    parser.add_argument("--json", action="store_true", help="Print JSON instead of Markdown.")
    args = parser.parse_args()

    report = run_benchmark(warmup=args.warmup, iters=args.iters, device_str=args.device)
    if args.json:
        print(json.dumps(asdict(report), indent=2))
    else:
        print(format_markdown_table(report))


if __name__ == "__main__":
    main()

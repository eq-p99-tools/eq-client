# Version 1 policy examples

These synthetic records follow the [agent contract](../../../../docs/agent-architecture-spec.md).
Each `.msgpack` file contains one named map. On TCP, prepend an unsigned
four-byte big-endian payload length to each map. Lengths exclude the prefix
and are limited to 4 MiB. Compare decoded values with the matching JSON,
using a relative tolerance of 1e-5 for floats. Map order and float widths can
differ across languages.

| File stem | Contents |
| --- | --- |
| `observation_solo` | One observation with a camp filter and a pending invite |
| `observation_group` | One observation with a roster, target and group threat |
| `intent_concurrent` | Assist, auto-attack and Kick in a single request |
| `intent_steer`, `intent_stick`, `intent_navigate`, `intent_face`, `intent_clear` | Other concurrent movement, combat and social choices |
| `ipc_tick_batch` | One request with two independent steps |
| `ipc_action_batch` | Matching replies with the actor's policy version |
| `trajectory_human_takeover` | An uncompressed recording with four intervals |

The `.eqtraj` recording starts with the eight bytes `EQTRJ001`, then a framed
`TrajectoryFileHeader`, then framed observations and inputs paired in
`TrajectoryFrame` records. Its mirror uses `header` and `frames` keys.
The same episode spans an assist,
manual intervention, handback and a missed decision. Recurrent state resets
on handback. The next input marks **the preceding interval** as fallback.

Run `cargo +1.99.0 test -p eq-client-agent --locked` to verify these files.
Keep live recordings and debug text out of source control.

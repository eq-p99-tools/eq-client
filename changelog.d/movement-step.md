- The player's movement now runs as one function with no engine in it,
  `eq_client_movement::step(inputs, state, sender)` (architecture review
  2026-11-29, D1 step 4): the renderer's input system reads the engine,
  calls it and says what it hands back. The crate also takes the session
  worker's answer to a move (`Controls::answered`) and tracks the server's
  placements (`Placements`), which the renderer did before. No movement
  rule, log line or sent message changes.
- The first movement tests that run whole frames without the engine: a
  walk on a floor, a lift ride across a long frame, a walk off a boat that
  moved, auto-duck under a low ceiling, and melee positioning at a zone
  line.

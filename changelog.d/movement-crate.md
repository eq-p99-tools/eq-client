- The player's own movement decision now lives in a crate of its own,
  `eq-client-movement`, with no engine in it (architecture review 2026-11-29,
  D1 step 4). The renderer keeps the systems that read the engine and write
  back to it, and the movement tests that run through the engine. No movement
  rule, log line or sent message changes: the code moved as it was, the names
  the renderer reaches gained docs, and the switches only tests set sit behind
  the crate's `testing` feature. CI also builds and tests the crate alone,
  without the engine's derives.

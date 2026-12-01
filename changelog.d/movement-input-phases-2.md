- Three more phases of the movement input system are their own files of
  small functions: reading the keys and turning the player
  (`motion/steer.rs`), the swim and ground frame producers
  (`motion/frames.rs`), and the gates a sample passes (`motion/gate.rs`).
  No behavior change is intended. A test helper for the control files no
  longer lets two tests take the same temporary folder.

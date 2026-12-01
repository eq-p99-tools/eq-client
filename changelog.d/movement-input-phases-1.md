- The movement input system takes its parameters as two sets, what it reads
  and what it changes, and its first two phases are their own files of small
  functions: the gates a frame passes before any key is read
  (`motion/enter.rs`), and what it settles before it reads the keys for a
  move (`motion/ready.rs`). No behavior change is intended.

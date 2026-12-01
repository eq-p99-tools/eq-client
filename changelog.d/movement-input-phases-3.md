- Two more phases of the movement input system are their own files of
  small functions: the body a sample moves, the world it meets and where
  the carriers left it (`motion/place.rs`), and the time the sample covers,
  the mouse's part of its heading and what the keys ask (`motion/aim.rs`).
  The system now borrows its two parameter sets. No behavior change is
  intended.

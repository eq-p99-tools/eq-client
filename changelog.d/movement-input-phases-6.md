- The last two phases of the movement input system are their own files
  of small functions: the sample a step proposes (`motion/propose.rs`)
  and building and sending it, with what a sent sample leaves behind
  (`motion/send.rs`). The system itself is now only the fourteen phase
  calls. No behavior change is intended.

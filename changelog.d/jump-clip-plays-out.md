- A jump animation that has started plays to its end. It was replaced by
  the run or the standing pose as soon as the upward speed fell under the
  picker's threshold, 0.1 s into a running jump and 0.17 s into a standing
  one. The original keeps a playing jump clip until it finishes and starts
  what the picker asks for after it, and does not start the clip again for
  a second jump inside it.
- The clips the original plays once (the two jumps, the crouch, sitting
  down, kneeling) end on their last frame, as the original's do. They ran
  one frame interval longer, 0.1 s for most models.

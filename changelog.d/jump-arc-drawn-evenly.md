- A jump or fall taken while running is drawn as an even arc. The physics
  move the height once every 50 ms step, and a running sample is walked in
  shorter pieces, so a piece with no step in it was drawn flat for two or
  three frames and the next one steep, several times a jump. Each step's
  height is now drawn over the 50 ms after the step, at the same times
  whatever the length of the samples, so the arc is drawn up to one step
  behind the simulation and never ahead of it. A sample that comes down
  through the air is also drawn when it is sent, like the rise before it,
  instead of a frame later when the local worker answers. Drawing only:
  the positions sent, their times and the physics are unchanged.

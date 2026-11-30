- Check an answer group's admission once (architecture review 2026-11-29,
  D2): the reducer hands 21 groups whole to one function each in
  `world::answers`, which checks the admission and then reads the answer.
  These are the groups whose answers all applied the same rule, the current
  session's admission or the update is marked ignored, so no behavior
  changes. The other groups keep their per-answer checks for now.

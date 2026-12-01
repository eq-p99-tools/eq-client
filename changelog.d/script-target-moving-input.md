- `target.moving` now reads a target that walks or runs on servers that send no motion deltas,
  such as newer `EQEmu`: forward input counts as moving, as the drawn walk already does.
- The root, keep away and nuke example guards each reading with `known()`, so a kill between two
  lines ends the loop instead of stopping the run, and it waits for the target's root line
  rather than the caster's own.

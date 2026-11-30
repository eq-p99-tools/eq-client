- Decide who moves the player in a fight, whether a frame follows and tries
  clear surface motion, and whether the ground frame runs it, in
  `eq-client-core::movement::frame` as tested functions of plain facts
  (`breaks_hold`, `manual`, `melee_context_holds`, `melee_turn`,
  `orbit_input_paused`, `surface_input`, `surface_continues`,
  `surface_eligible`, `ground_frame`). `motion::input` applies the verdicts.
  No behavior change.

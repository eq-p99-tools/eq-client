- Move more of a movement frame's decisions into
  `eq_client_core::movement::frame` as functions of plain facts, with tests:
  whether a guide's goal or the keys turn the facing (`follows_guidance`,
  `owns_key_turn`), whether the display catches up to a released key now
  (`released`, with `ordinary_ground`), whether the body is known to be out
  of swimming water (`out_of_swim`), whether the frame sends no move at all
  (`idles`), and whether a diagonal goes as one combined step
  (`combines_diagonal`). No behavior change is intended.

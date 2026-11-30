- Move the decisions about the sample a movement frame sends into
  `eq_client_core::movement::frame` as functions of plain facts, with tests:
  whether a follow steps, ends or waits (`follow_turn`), whether the
  candidate's headroom is tested (`probes_headroom`), whether the sent
  heading takes the facing at once (`heading_snaps`), whether a boat's deck
  is looked for under the landing (`probes_carrier_floor`), where the
  sample's vertical speed comes from (`vertical_speed`), whether its path is
  kept as a dry pose (`dry_pose`), whether the swim's recorded controls go
  with it (`owned_swim`), where its budget starts (`budgets_from_now`),
  whether a ducked player's return to standing is asked for
  (`automatic_return`), what the water does to a fall and to the wet
  velocity (`water_ends_fall`, `wet_carry`), how its yaw was chosen
  (`sent_yaw`, with `SentYaw` now in core), whether it moved the player
  (`sample_moves`), and whether it is drawn before its answer (`previews`,
  `own_ground_step`). No behavior change is intended.

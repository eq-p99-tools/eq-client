- Move more of a movement frame's decisions into
  `eq_client_core::movement::frame` as functions of plain facts, with tests:
  whether the display may catch up to a released key (`release_safe`),
  whether the established swim frames go on without the keys
  (`passive_swim`), whether the swim frames run a frame (`swim_frame`), and
  whether a boat or a lift, liquid support or a door's release serves the
  player this frame (`follows_carriers`, `walks_on_liquid`,
  `releases_doors`). No behavior change is intended.

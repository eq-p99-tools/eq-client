- Move the last four decisions the movement system made in place into
  `eq_client_core::movement::frame`, with tests: whether the body is in the
  air (`airborne`, with `unsupported`), whether a jump takes off
  (`launches`), whether a step refused for headroom arms the automatic duck
  (`arms_auto_duck`), and whether a script's step is refused for its drop
  (`script_drop_refusal`). The ducked trial and the drop forecast stay in
  the renderer, which hands them over to be run only when a rule needs
  them. No behavior change is intended.

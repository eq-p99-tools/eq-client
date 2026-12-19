- Development: the session-wide state every part of the renderer reads (its
  stages, the viewer settings, the real clock, the generation table and the
  settings profile files) is now its own crate, `eq-client-state`, the first
  step of splitting the renderer. Nothing changes in play.

- **Breaking:** the unused script mode that waited for window focus is gone,
  with `script::InputMode`, `Script::input_mode`,
  `ViewerConfig::script_input_mode`, `Phase::WaitingForFocus` and
  `Phase::WaitingForPointer`. Scripts already ran without focus on every
  server.

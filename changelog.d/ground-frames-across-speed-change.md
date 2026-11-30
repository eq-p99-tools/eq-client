- Fix movement freezing after a run speed change mid-session (Spirit of Wolf,
  snare, bard songs, root and its end), where every step snapped back until a
  relog. Repins eq-network to the fix, which measures a step across the change
  at each speed over its own span.

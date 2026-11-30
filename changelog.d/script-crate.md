- The script language (parser and steps, compiler, expressions, the run loop,
  programs and run status) and the workbench's documents, breakpoints and
  syntax colors now live in a new crate, `eq-client-script`, which the
  renderer uses. It depends on `eq-client-core` and three small Bevy crates
  only. No behavior change is intended.

- Every system that holds the outbox now takes it as a writer, so Bevy
  knows the commands it queues and never runs two such systems at once,
  whatever order the schedule leaves open. A lock that an earlier panic
  poisoned is now handled one way everywhere: its value is used as it was
  left, with one warning in the log. Before, some places stopped working in
  silence (the session's news was no longer applied, refusals were no
  longer shown), some answered "Too many requests at once" and some
  stopped the client. Nothing changes in play unless a panic has happened.

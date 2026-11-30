- Hand every other answer group to a function of its own
  (architecture review 2026-11-29, D2): the reducer's arms for 15 more
  groups move to `world::answers` as they were, each answer keeping the
  admission check it had, so the reducer's table is one call per group.
  `OfferAnswer` stays in the reducer, where one of its answers is not read.
  No behavior change.

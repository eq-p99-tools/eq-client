- Send raid commands through eq-network's stamped command group
  (`ClientCommand::Raid(stamp.on(RaidCommand::..))`) and read the raid refusal
  from its admitted answer. The outbox's `Stamp` is now eq-network's own
  `stamp::Stamp`, re-exported as `eq_client_core::stamp`. No behavior change.

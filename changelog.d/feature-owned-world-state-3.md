- Six more features own their part of the client's world: the player's own
  stun and unconsciousness (`world::control::Control`), the chat server's
  channels and link (`world::channels::Channels`), the login server's
  worlds, the world server's characters and its answers to a creation or a
  name (`world::login::Login`), corpse auto-consent
  (`world::corpse_consent::AutoConsent`), the server's answers to an assist
  (`world::assist::Assist`), and the player's own death, its threshold and
  a bleed-out not yet reported (`world::dying::Dying`). The world's public
  readers are unchanged. No behavior change is intended.

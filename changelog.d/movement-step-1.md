- The movement input system's fourteen phases no longer touch the engine.
  The system reads the engine once a frame into a plain record (keys,
  camera, clock, world, options, mouse), hands the phases a plain set of
  writes, and writes the lines they said to the chat after the last one.
  They send through `eq_client_core::outbox::Sender`, which the outbox
  implements, and read the keys as
  `eq_client_core::movement::keys::Keyboard`. No behavior change is
  intended.

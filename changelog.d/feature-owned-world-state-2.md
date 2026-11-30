- Let the questions that wait for the player's consent own their part of
  the client's world (architecture review 2026-11-29, D2): the offered
  resurrection and translocate, the duel's challenge, the session's last
  closing and the last refusal are `world::consents::Consents`. The offers'
  refused answers go through the reducer's one admission check like every
  other group (`offer_answer`); a refused sacrifice is still only counted
  in the gap file, whatever its admission. No behavior change.

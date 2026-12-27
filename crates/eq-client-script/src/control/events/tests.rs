use super::*;

fn offer(seq: u64) -> Value {
    json!({"kind":"offer","seq":seq,"id":1,"inviter":"Rin"})
}

#[test]
fn retained_entries_have_a_strict_read_boundary_and_do_not_repeat() {
    let mut journal = Journal::default();
    for _ in 0..=LIMIT {
        journal.push(&Event::Chat {
            channel: ChannelName::Say,
            sender: Some("Rin".into()),
            text: "/invite".into(),
            truncated: false,
        });
    }
    let doc = journal.json();
    assert_eq!(doc["entries"].as_array().unwrap().len(), LIMIT);
    assert_eq!(read(&doc, Some(0)), Err(GAP));
    let page = read(&doc, Some(1)).unwrap();
    let rows = page["entries"].as_array().unwrap();
    assert_eq!(rows.len(), LIMIT);
    assert_eq!(rows[0]["seq"], 2);
    assert_eq!(rows[1]["seq"], 3);
    assert_eq!(rows[0]["text"], rows[1]["text"]);
    assert_eq!(
        read(&doc, page["cursor"].as_u64()).unwrap()["entries"],
        json!([])
    );
    assert_eq!(read(&doc, None).unwrap()["entries"], json!([]));
}

#[test]
fn a_known_loss_invalidates_an_old_decision_and_allows_a_fresh_baseline() {
    let mut journal = Journal::default();
    journal.push(&Event::Offer {
        id: 4,
        inviter: "Rin".into(),
    });
    journal.gap();
    journal.push(&Event::OfferCleared);
    assert_eq!(read(&journal.json(), Some(1)), Err(GAP));
    let recovered = read(&journal.json(), None).unwrap();
    assert_eq!(recovered, json!({"cursor":3,"entries":[]}));
    journal.push(&Event::Offer {
        id: 5,
        inviter: "Rin".into(),
    });
    let fresh = read(&journal.json(), Some(3)).unwrap();
    assert_eq!(
        fresh["entries"],
        json!([{"kind":"offer","seq":4,"inviter":"Rin","id":5}])
    );
}

#[test]
fn a_missing_duplicate_or_reordered_event_cannot_describe_a_continuous_range() {
    for entries in [
        vec![offer(41), offer(43)],
        vec![offer(41), offer(41), offer(42), offer(43)],
        vec![offer(42), offer(41), offer(43)],
        vec![offer(41), offer(42)],
    ] {
        let status = json!({"cursor":43,"entries":entries});
        assert_eq!(read(&status, Some(40)), Err(GAP));
        assert_eq!(read(&status, Some(44)), Err(GAP));
    }
}

#[test]
fn malformed_and_unbounded_events_cannot_cross_the_bridge() {
    for row in [
        json!({"seq":1,"kind":"offer","id":4,"inviter":"Rin","raw":"diagnostic"}),
        json!({"seq":1,"kind":"offer","id":4,"inviter":"Rin\n"}),
        json!({"seq":1,"kind":"chat","channel":"say","sender":"Rin","text":"x".repeat(129),"truncated":false}),
        json!({"seq":1,"kind":"health","spawn_id":1,"percent":101}),
        json!({"seq":1,"kind":"offer_cleared","diagnostic":1}),
        json!({"seq":1,"kind":"unknown"}),
    ] {
        let doc = json!({"cursor":1,"entries":[row]});
        assert_eq!(read(&doc, Some(0)), Err(BAD), "{doc}");
    }
    let doc = json!({"cursor":1,"entries":vec![offer(1);LIMIT+1]});
    assert_eq!(read(&doc, None), Err(BAD));
}

#[test]
fn only_lost_combat_reports_allow_a_decision_to_be_rechecked() {
    let mut journal = Journal::default();
    let swing = Event::Damage {
        source_id: 23,
        target_id: 24,
        result: Strike::Miss,
        spell_id: None,
        amount: None,
    };
    for _ in 0..40 {
        journal.push(&swing);
    }
    assert_eq!(journal.json()["decision_floor"], 0);
    assert_eq!(read(&journal.json(), Some(0)), Err(GAP));
    journal.push(&Event::OfferCleared);
    for _ in 0..LIMIT {
        journal.push(&swing);
    }
    assert_eq!(journal.json()["decision_floor"], 41);
    journal.gap();
    for _ in 0..40 {
        journal.push(&swing);
    }
    assert_eq!(journal.json()["decision_floor"], 58);
}

//! Which topics may be published to and subscribed to. A broker answers
//! one it finds malformed by cutting the connection, and with it every
//! entity's, so none may leave Marge.

/// Whether a topic is one at all: the MQTT standard's rules, with the
/// characters it advises against refused too, as on the oracle.
fn sound(topic: &str) -> bool {
    let refused = |c: char| c.is_control() || matches!(c, '\u{fdd0}'..='\u{fdef}') || c as u32 & 0xfffe == 0xfffe;
    !topic.is_empty() && topic.len() <= 65535 && !topic.contains(refused)
}

/// Whether messages may be published to `topic`.
pub fn can_publish(topic: &str) -> bool {
    sound(topic) && !topic.contains(['+', '#'])
}

/// Whether `filter` may be subscribed to: a wildcard is a whole level, and
/// `#` the last.
pub fn can_subscribe(filter: &str) -> bool {
    let mut levels = filter.split('/').peekable();
    let mut whole = true;
    while let Some(level) = levels.next() {
        whole &= !level.contains(['+', '#']) || level == "+" || level == "#" && levels.peek().is_none();
    }
    sound(filter) && whole
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn topics_are_taken_as_on_the_oracle() {
        let rows: Vec<(String, usize, bool, bool)> =
            serde_json::from_str(include_str!("../../tests/data/topic_vectors.json")).unwrap();
        assert!(rows.len() > 1500);
        for (text, times, publish, subscribe) in rows {
            let topic = text.repeat(times);
            assert_eq!((can_publish(&topic), can_subscribe(&topic)), (publish, subscribe), "{text:?} x {times}");
        }
    }

    proptest! {
        /// What may be published to may be listened on, and hears itself.
        #[test]
        fn a_topic_hears_itself(topic in "[a-c/+#$\u{0}\u{7f}\u{fdd0}\u{e9}]{0,12}") {
            if can_publish(&topic) {
                prop_assert!(can_subscribe(&topic) && super::super::topic_matches(&topic, &topic));
            }
        }
    }
}

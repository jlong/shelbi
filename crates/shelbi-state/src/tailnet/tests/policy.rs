//! The suggested rule, for each kind of machine on both ends.

use super::*;

const ME: u64 = 1;
const SOMEONE: u64 = 2;

fn node(name: &str, os: &str, tags: &[&str], owner: u64) -> Node {
    let tags: Vec<String> = tags.iter().map(|t| t.to_string()).collect();
    Node {
        id: format!("n-{name}"),
        dns_name: format!("{name}.tail0000.ts.net"),
        os: os.into(),
        owner: tags.is_empty().then_some(owner),
        tags,
        ..Node::default()
    }
}

fn tailnet(me: Node, peers: Vec<Node>) -> Status {
    let mut status = Status::not_running();
    (status.me, status.peers) = (Some(me), peers);
    status.logins = [(ME, "me@example.com".to_string()), (SOMEONE, "other@example.com".to_string())].into();
    status
}

/// This plan's setup: five devices with one tag, the phone too, which also has
/// another. `devbox` has its Tailscale SSH server on already.
fn one_tag() -> Status {
    let tag = "tag:my-devices";
    let mut devbox = node("devbox", "linux", &[tag], ME);
    devbox.ssh_host_keys = vec!["ssh-ed25519 AAAA".into()];
    let phone = node("iphone-14-pro", "iOS", &["tag:opine", tag], ME);
    let peers = vec![devbox, phone, node("mac2", "macOS", &[tag], ME), node("ohmacky", "linux", &[tag], ME)];
    tailnet(node("mac1", "macOS", &[tag], ME), peers)
}

fn rules(status: &Status, machine: &str) -> (Rule, Option<Rule>) {
    match suggest(status, &format!("n-{machine}"), "jlong").expect("a suggestion") {
        Suggestion::Add { rule, narrower } => (rule, narrower),
        Suggestion::None(why) => panic!("{why}"),
    }
}

fn no_rule(status: &Status, machine: &str) -> String {
    match suggest(status, &format!("n-{machine}"), "jlong").expect("a suggestion") {
        Suggestion::None(why) => why,
        Suggestion::Add { rule, .. } => panic!("{rule:?}"),
    }
}

#[test]
fn the_rules_text_names_every_device_it_lets_in() {
    let (rule, narrower) = rules(&one_tag(), "ohmacky");
    assert_eq!(
        rule.text,
        "\"ssh\": [{\n  \"action\": \"accept\",\n  \"src\":    [\"tag:my-devices\"],\n  \
         \"dst\":    [\"tag:my-devices\"],\n  \"users\":  [\"jlong\"]\n}]"
    );
    assert_eq!(
        rule.allows,
        "Every device that has tag:my-devices, iphone-14-pro included, can then sign in as jlong, with no key, on \
         every machine that has tag:my-devices and accepts Tailscale SSH: devbox and ohmacky. Those are devbox, \
         iphone-14-pro, mac1, mac2 and ohmacky."
    );
    assert_eq!(rule.lets_in, ["devbox", "iphone-14-pro", "mac1", "mac2", "ohmacky"]);
    assert!(rule.steps.is_empty());

    let narrower = narrower.expect("the form for this computer alone");
    assert!(narrower.text.starts_with("\"tagOwners\": { \"tag:shelbi-hub\": [\"autogroup:admin\"] },\n\n\"ssh\""));
    assert!(narrower.text.contains("\"src\":    [\"tag:shelbi-hub\"],\n  \"dst\":    [\"tag:my-devices\"]"));
    assert_eq!(narrower.lets_in, ["mac1"]);
    assert_eq!(
        narrower.allows,
        "Only mac1 can then sign in as jlong, with no key, on every machine that has tag:my-devices and accepts \
         Tailscale SSH: devbox and ohmacky."
    );
    assert!(narrower.steps[0].contains("then to mac1 only"));
}

#[test]
fn a_tag_only_this_computer_has_is_used_as_it_is() {
    let mut status = one_tag();
    status.me.as_mut().unwrap().tags.push("tag:hub".into());
    let (rule, narrower) = rules(&status, "ohmacky");
    assert!(rule.text.contains("\"src\":    [\"tag:hub\"]"));
    assert_eq!((rule.lets_in, narrower), (vec!["mac1".to_string()], None));

    // The suggested tag isn't narrower once another device has it.
    let mut status = one_tag();
    status.peers[1].tags.push(HUB_TAG.into());
    assert_eq!(rules(&status, "ohmacky").1, None);
}

#[test]
fn a_rule_for_a_person_names_their_phone() {
    let peers = vec![
        node("ohmacky", "linux", &["tag:server"], ME),
        node("iphone", "iOS", &[], ME),
        node("laptop", "macOS", &[], SOMEONE),
    ];
    let (rule, narrower) = rules(&tailnet(node("mac1", "macOS", &[], ME), peers), "ohmacky");
    assert!(rule.text.contains("\"src\":    [\"me@example.com\"],\n  \"dst\":    [\"tag:server\"]"), "{}", rule.text);
    assert!(rule.allows.starts_with("Every device signed in to Tailscale as you, iphone included, can then sign in"));
    assert_eq!(rule.lets_in, ["iphone", "mac1"]);
    // Tagging this computer would take its user away from it.
    assert_eq!(narrower, None);
}

#[test]
fn your_own_untagged_machine_has_tailscales_default_rule() {
    let peers = vec![node("mini", "linux", &[], ME), node("laptop", "macOS", &[], SOMEONE)];
    let status = tailnet(node("mac1", "macOS", &[], ME), peers);
    let (rule, narrower) = rules(&status, "mini");
    assert!(rule.text.contains("\"src\":    [\"autogroup:member\"],\n  \"dst\":    [\"autogroup:self\"]"));
    assert!(rule.allows.contains("Yours are mac1 and mini.") && rule.allows.contains("default policy already has"));
    assert_eq!(narrower, None);
    assert!(no_rule(&status, "laptop").starts_with("laptop belongs to someone else"));
}

#[test]
fn a_tagged_hub_reaches_only_tagged_machines() {
    let status = tailnet(node("mac1", "macOS", &["tag:hub"], ME), vec![node("mini", "linux", &[], ME)]);
    assert_eq!(
        no_rule(&status, "mini"),
        "A tagged machine can only use Tailscale SSH to reach other tagged machines, and mini has no tag."
    );
}

#[test]
fn a_user_name_cant_change_what_the_rule_says() {
    let odd = text("tag:a", "tag:b", "x\"], \"users\": [\"*");
    assert_eq!(odd.matches("\"users\":").count(), 1, "{odd}");
    assert_eq!(suggest(&one_tag(), "n-gone", "jlong"), None);
}

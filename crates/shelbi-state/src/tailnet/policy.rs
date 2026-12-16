//! The rule a tailnet's policy needs before this computer can sign in to a
//! machine with Tailscale SSH (`Plans/tailnet-machines.md`, section 10).
//!
//! **Shelbi never edits the policy.** It suggests a rule, to copy into the admin
//! console, and says what the rule allows with the names of the real devices:
//! a rule for a tag lets in everything that has the tag, a phone too. Where that
//! is more than this computer, a narrower form comes with it.

use std::collections::BTreeSet;

use serde_json::json;

use super::{Node, Status};

/// Where a tailnet's policy is edited.
pub const ACCESS_CONTROLS: &str = "https://login.tailscale.com/admin/acls";
/// The tag suggested for this computer alone.
const HUB_TAG: &str = "tag:shelbi-hub";
/// Goes with every rule.
pub const PORT_22: &str = "Your policy's network rules have to allow port 22 to the machine as well.";

/// A rule to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The text to copy, as it goes into the policy file.
    pub text: String,
    /// What to do, in order, when that is more than adding the text.
    pub steps: Vec<String>,
    /// What it allows, naming every device it lets in.
    pub allows: String,
    /// Every device that could sign in with it, by name.
    pub lets_in: Vec<String>,
}

/// What to do about the policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Suggestion {
    /// Add `rule`, or the `narrower` one, which lets in this computer alone.
    Add { rule: Rule, narrower: Option<Rule> },
    /// No rule can allow it, and why.
    None(String),
}

/// The rule that lets this computer sign in as `user` to the machine with this
/// [`Node::id`]. `None` when `status` doesn't know both.
pub fn suggest(status: &Status, machine: &str, user: &str) -> Option<Suggestion> {
    let (me, machine) = (status.me.as_ref()?, status.peer(machine)?);
    let all = || std::iter::once(me).chain(&status.peers);
    let owned_by = |owner: Option<u64>| all().filter(move |n| owner.is_some() && n.owner == owner);

    let Some(to) = rarest_tag(status, machine) else {
        if !me.tags.is_empty() {
            let why = "A tagged machine can only use Tailscale SSH to reach other tagged machines";
            return Some(Suggestion::None(format!("{why}, and {} has no tag.", machine.name())));
        }
        if me.owner.is_none() || machine.owner != me.owner {
            let why = format!("{} belongs to someone else on your tailnet, and has no tag", machine.name());
            return Some(Suggestion::None(format!("{why}. Tailscale SSH can't be allowed to it from here.")));
        }
        let lets_in = names(owned_by(me.owner));
        let allows = format!(
            "Everyone on your tailnet can then sign in as {user}, with no key, to their own devices that accept \
             Tailscale SSH. Yours are {}. Tailscale's default policy already has this rule, with \"check\", which asks \
             you to approve the sign-in in a browser now and then.",
            list(&lets_in)
        );
        let rule = Rule { text: text("autogroup:member", "autogroup:self", user), steps: Vec::new(), allows, lets_in };
        return Some(Suggestion::Add { rule, narrower: None });
    };

    let accepts = |n: &&Node| n.tags.contains(&to) && (n.offers_ssh() || n.id == machine.id);
    let targets = list(&names(all().filter(accepts)));
    let target = format!("as {user}, with no key, on every machine that has {to} and accepts Tailscale SSH: {targets}");

    let Some(from) = rarest_tag(status, me) else {
        let login = status.logins.get(&me.owner?)?;
        let lets_in = names(owned_by(me.owner));
        let allows = format!(
            "Every device signed in to Tailscale as you{} can then sign in {target}. {}",
            calls_out(owned_by(me.owner)),
            these(&lets_in)
        );
        let rule = Rule { text: text(login, &to, user), steps: Vec::new(), allows, lets_in };
        return Some(Suggestion::Add { rule, narrower: None });
    };
    let tagged = || all().filter(|n| n.tags.contains(&from));
    let lets_in = names(tagged());
    let is_only_me = lets_in.len() == 1;
    let allows = match is_only_me {
        true => format!("Only {} can then sign in {target}.", me.name()),
        false => format!(
            "Every device that has {from}{} can then sign in {target}. {}",
            calls_out(tagged()),
            these(&lets_in)
        ),
    };
    let rule = Rule { text: text(&from, &to, user), steps: Vec::new(), allows, lets_in };
    // Someone may have the tag on other devices already.
    let hub_tagged = all().filter(|n| n.id == me.id || n.tags.iter().any(|t| t == HUB_TAG));
    let lets_in = names(hub_tagged);
    let narrower = (!is_only_me && lets_in.len() == 1).then(|| Rule {
        text: format!("\"tagOwners\": {{ \"{HUB_TAG}\": [\"autogroup:admin\"] }},\n\n{}", text(HUB_TAG, &to, user)),
        steps: vec![
            format!("Add {HUB_TAG} to the policy, then to {} only. It keeps its other tags.", me.name()),
            "Add the rule.".into(),
        ],
        allows: format!("Only {} can then sign in {target}.", me.name()),
        lets_in,
    });
    Some(Suggestion::Add { rule, narrower })
}

/// The tag of `node` that the fewest devices have, so that a rule for it allows
/// the least.
fn rarest_tag(status: &Status, node: &Node) -> Option<String> {
    let have = |tag: &String| status.me.iter().chain(&status.peers).filter(|n| n.tags.contains(tag)).count();
    node.tags.iter().min_by_key(|tag| (have(tag), tag.to_string())).cloned()
}

/// The `ssh` section of a policy with one rule. It names the one user: with a
/// tag as its source, `autogroup:nonroot` would let that sign in as anyone.
fn text(from: &str, to: &str, user: &str) -> String {
    format!(
        "\"ssh\": [{{\n  \"action\": \"accept\",\n  \"src\":    [{}],\n  \"dst\":    [{}],\n  \"users\":  [{}]\n}}]",
        json!(from),
        json!(to),
        json!(user)
    )
}

fn names<'a>(nodes: impl Iterator<Item = &'a Node>) -> Vec<String> {
    let named = |n: &Node| match n.name() {
        "" => n.ips.first().map(ToString::to_string).unwrap_or_else(|| n.id.clone()),
        name => name.to_string(),
    };
    nodes.map(named).collect::<BTreeSet<_>>().into_iter().collect()
}

/// ", your iphone-14-pro included,": the devices among `nodes` nobody thinks of
/// as signing in to anything.
fn calls_out<'a>(nodes: impl Iterator<Item = &'a Node>) -> String {
    let is_handheld = |n: &&Node| ["ios", "android", "tvos"].contains(&n.os.to_ascii_lowercase().as_str());
    let handhelds = names(nodes.filter(is_handheld));
    match handhelds.is_empty() {
        true => String::new(),
        false => format!(", {} included,", list(&handhelds)),
    }
}

fn these(names: &[String]) -> String {
    match names {
        [one] => format!("That is {one}."),
        names => format!("Those are {}.", list(names)),
    }
}

/// "devbox, mac2 and ohmacky".
fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

#[cfg(test)]
#[path = "tests/policy.rs"]
mod tests;

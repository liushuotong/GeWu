//! Expansion state for one transcript.
//!
//! Which thought, tool output, and tool run the user opened is a UI concern,
//! but every front-end of [`crate::render`] needs the same semantics. State is
//! keyed by [`ViewCtx::block_key`](crate::render::ViewCtx::block_key) rather
//! than a position, so a reloaded or prepended transcript keeps its cards
//! open: the key travels with the block, the index does not.
//!
//! Tool runs store a *toggle* rather than an "open" flag: ordinary runs
//! default closed and workflow runs default open, so one set expresses both.

use std::collections::HashSet;

use gewu_client::session::Block;

use crate::render::same_tool_run;

/// What a transcript toggle acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpansionKind {
    /// A thought block's reasoning text.
    Thought,
    /// A tool call's full output.
    Output,
    /// A run of tool calls drawn as one card.
    Group,
}

impl ExpansionKind {
    /// Parse a browser `data-action` value.
    pub fn from_action(action: &str) -> Option<Self> {
        Some(match action {
            "toggle_thought" => Self::Thought,
            "toggle_tool" => Self::Output,
            "toggle_group" => Self::Group,
            _ => return None,
        })
    }
}

/// Expansion state for one transcript, keyed by block key.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TranscriptExpansion {
    thoughts: HashSet<String>,
    outputs: HashSet<String>,
    /// Runs toggled away from their default: ordinary runs opened, workflow
    /// runs collapsed.
    groups: HashSet<String>,
}

impl TranscriptExpansion {
    /// Flip one block or run from its current state.
    pub fn toggle(&mut self, kind: ExpansionKind, key: &str) {
        let set = match kind {
            ExpansionKind::Thought => &mut self.thoughts,
            ExpansionKind::Output => &mut self.outputs,
            ExpansionKind::Group => &mut self.groups,
        };
        if !set.remove(key) {
            set.insert(key.to_owned());
        }
    }

    /// Open or close one thought or tool output. Runs need their default to
    /// know which state is the flip, so callers use [`Self::set_group`];
    /// passing `Group` here assumes a closed-by-default run.
    pub fn set(&mut self, kind: ExpansionKind, key: &str, open: bool) {
        let set = match kind {
            ExpansionKind::Thought => &mut self.thoughts,
            ExpansionKind::Output => &mut self.outputs,
            ExpansionKind::Group => return self.set_group(key, open, false),
        };
        if open {
            set.insert(key.to_owned());
        } else {
            set.remove(key);
        }
    }

    pub fn thought_open(&self, key: &str) -> bool {
        self.thoughts.contains(key)
    }

    pub fn output_open(&self, key: &str) -> bool {
        self.outputs.contains(key)
    }

    /// Whether the run starting at `key` is open. `default_open` carries the
    /// workflow-run rule: those stay visible unless explicitly collapsed.
    pub fn group_open(&self, key: &str, default_open: bool) -> bool {
        default_open != self.groups.contains(key)
    }

    /// Open or close one run, given its default.
    pub fn set_group(&mut self, key: &str, open: bool, default_open: bool) {
        if open != default_open {
            self.groups.insert(key.to_owned());
        } else {
            self.groups.remove(key);
        }
    }

    pub fn clear(&mut self) {
        self.thoughts.clear();
        self.outputs.clear();
        self.groups.clear();
    }

    /// Re-anchor run toggles after a rebuild changed which block starts a run.
    ///
    /// `keys` are the model's per-block keys after the rebuild (as
    /// [`crate::render::ViewCtx::block_key`] reports them). A run keeps the
    /// toggle of any block it now contains, so prepending tool calls to an
    /// open run leaves it open at its new, earlier start.
    pub fn regroup(&mut self, keys: &[String], blocks: &[Block]) {
        if self.groups.is_empty() {
            return;
        }
        let toggled = std::mem::take(&mut self.groups);
        let mut index = 0;
        while index < keys.len() {
            let mut end = index + 1;
            while end < keys.len() && same_tool_run(&blocks[end - 1], &blocks[end]) {
                end += 1;
            }
            if keys[index..end].iter().any(|key| toggled.contains(key)) {
                self.groups.insert(keys[index].clone());
            }
            index = end;
        }
    }
}

/// The first block of the tool run containing `index`, clamped into range.
pub fn run_start(blocks: &[Block], index: usize) -> usize {
    let Some(mut first) = blocks.len().checked_sub(1).map(|last| index.min(last)) else {
        return 0;
    };
    while first > 0 && same_tool_run(&blocks[first - 1], &blocks[first]) {
        first -= 1;
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> Block {
        Block::Tool {
            tool: name.into(),
            input: String::new(),
            output: None,
            images: Vec::new(),
            status: None,
            question: None,
            invocation_id: None,
            execution_link: None,
        }
    }

    #[test]
    fn toggles_flip_membership() {
        let mut expansion = TranscriptExpansion::default();
        expansion.toggle(ExpansionKind::Output, "tool:a");
        assert!(expansion.output_open("tool:a"));
        expansion.toggle(ExpansionKind::Output, "tool:a");
        assert!(!expansion.output_open("tool:a"));
        expansion.toggle(ExpansionKind::Thought, "block:1");
        assert!(expansion.thought_open("block:1"));
    }

    #[test]
    fn group_defaults_follow_workflow_runs() {
        let mut expansion = TranscriptExpansion::default();
        assert!(!expansion.group_open("tool:a", false));
        assert!(expansion.group_open("tool:wf", true));
        expansion.toggle(ExpansionKind::Group, "tool:a");
        expansion.toggle(ExpansionKind::Group, "tool:wf");
        assert!(expansion.group_open("tool:a", false));
        assert!(!expansion.group_open("tool:wf", true));
        expansion.set_group("tool:a", false, false);
        assert!(!expansion.group_open("tool:a", false));
    }

    #[test]
    fn regroup_moves_a_toggle_to_the_new_run_start() {
        let blocks = vec![tool("a"), tool("b")];
        let mut expansion = TranscriptExpansion::default();
        expansion.toggle(ExpansionKind::Group, "tool:b");
        expansion.regroup(&["tool:a".into(), "tool:b".into()], &blocks);
        assert!(expansion.group_open("tool:a", false));
        assert!(!expansion.group_open("tool:b", false));
    }

    #[test]
    fn run_start_walks_back_over_one_run() {
        let blocks = vec![
            tool("a"),
            tool("b"),
            Block::Assistant("x".into()),
            tool("c"),
        ];
        assert_eq!(run_start(&blocks, 1), 0);
        assert_eq!(run_start(&blocks, 2), 2);
        assert_eq!(run_start(&blocks, 3), 3);
        assert_eq!(run_start(&[], 9), 0);
    }
}

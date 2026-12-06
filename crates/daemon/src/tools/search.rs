//! ToolSearch: loads deferred tools, which the model knows only by name until it loads them
//! (docs/architecture/tools.md#toolsearch). The result is tool references, which the
//! provider expands into the tools' definitions after the cached prefix.

use futures_util::future::BoxFuture;
use hame_proto::conversation::{Block, ToolDef};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Access, Tool, ToolContext, ToolOutput, def, parse};

/// Most tools one `select:` loads.
const MAX_SELECT: usize = 64;
/// Words of a query past this are ignored.
const MAX_WORDS: usize = 32;

/// A deferred tool as search sees it.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub name: String,
    pub description: String,
    pub hint: &'static str,
}

impl Entry {
    /// The name split into lowercase words: `TaskCreate` is task, create.
    fn words(&self) -> Vec<String> {
        let mut words = Vec::new();
        let mut word = String::new();
        for c in self.name.chars() {
            if (c.is_uppercase() && !word.is_empty()) || c == '_' {
                words.push(std::mem::take(&mut word));
            }
            if c != '_' {
                word.extend(c.to_lowercase());
            }
        }
        words.push(word);
        words.retain(|w| !w.is_empty());

        words
    }

    /// How well `term` (lowercase) matches: a word of the name 10, part of one 5, part of
    /// the whole name 3, a word of the search hint 4, a word of the description 2.
    fn score(&self, term: &str) -> u32 {
        let name = self.name.to_lowercase();
        let words = self.words();
        let whole = |text: &str| {
            text.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .any(|w| w == term)
        };

        let name_points = if words.iter().any(|w| w == term) || name == term {
            10
        } else if words.iter().any(|w| w.contains(term)) {
            5
        } else if name.contains(term) {
            3
        } else {
            0
        };
        let hint_points = if whole(self.hint) { 4 } else { 0 };
        let description_points = if whole(&self.description) { 2 } else { 0 };

        name_points + hint_points + description_points
    }

    /// Whether `term` appears in its name, search hint or description.
    fn mentions(&self, term: &str) -> bool {
        [self.name.as_str(), self.hint, self.description.as_str()]
            .iter()
            .any(|text| text.to_lowercase().contains(term))
    }
}

pub(crate) struct ToolSearch {
    /// Every deferred tool.
    pub deferred: Vec<Entry>,
}

#[derive(Deserialize)]
struct Input {
    query: String,
    #[serde(default = "five")]
    max_results: usize,
}

fn five() -> usize {
    5
}

impl ToolSearch {
    /// The tools a query loads, best first.
    fn find(&self, query: &str, max_results: usize) -> Vec<&Entry> {
        let query = query.trim();
        if let Some(names) = query.strip_prefix("select:") {
            return names
                .split(',')
                .take(MAX_SELECT)
                .filter_map(|name| self.named(name.trim()))
                .collect();
        }
        if let Some(entry) = self.named(query) {
            return vec![entry];
        }

        let terms: Vec<String> = query
            .split_whitespace()
            .take(MAX_WORDS)
            .map(str::to_lowercase)
            .collect();
        let required: Vec<&str> = terms.iter().filter_map(|t| t.strip_prefix('+')).collect();
        let terms: Vec<&str> = terms.iter().map(|t| t.trim_start_matches('+')).collect();
        let mut scored: Vec<(u32, &Entry)> = self
            .deferred
            .iter()
            .filter(|entry| required.iter().all(|term| entry.mentions(term)))
            .map(|entry| (terms.iter().map(|term| entry.score(term)).sum(), entry))
            .filter(|(score, _)| *score > 0)
            .collect();
        scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));

        scored
            .into_iter()
            .take(max_results)
            .map(|(_, entry)| entry)
            .collect()
    }

    fn named(&self, name: &str) -> Option<&Entry> {
        self.deferred
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
    }
}

impl Tool for ToolSearch {
    fn def(&self) -> ToolDef {
        def(
            "ToolSearch",
            "Load deferred tools so you can call them. Some tools are listed by name only; \
             their definitions arrive once loaded, and they stay loaded for the rest of the \
             session. Query forms: \"select:TaskCreate,TaskList\" loads those tools by name; \
             an exact name loads that tool; plain words search names and descriptions, best \
             matches first; \"+word rest\" requires word and ranks by the rest.",
            json!({
                "query": {"type": "string", "description": "What to load: select:<names>, a name, or keywords"},
                "max_results": {"type": "number", "description": "Most tools to load from a keyword search (5 if left out)"},
            }),
            &["query"],
        )
    }

    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        Access::Other {
            needs_approval: false,
            read_only: true,
        }
    }

    fn run(&self, input: Value, _ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(async move {
            let input: Input = match parse(input) {
                Ok(input) => input,
                Err(output) => return output,
            };

            let found = self.find(&input.query, input.max_results);
            if found.is_empty() {
                return ToolOutput::text("No matching deferred tools found");
            }

            ToolOutput {
                content: found
                    .into_iter()
                    .map(|entry| Block::ToolReference {
                        name: entry.name.clone(),
                    })
                    .collect(),
                is_error: false,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search() -> ToolSearch {
        let entry = |name: &str, description: &str, hint| Entry {
            name: name.into(),
            description: description.into(),
            hint,
        };

        ToolSearch {
            deferred: vec![
                entry("TaskCreate", "Add a task to your task list", "todo plan"),
                entry("TaskList", "List every task in your task list", "todo"),
                entry("TaskStop", "Stop a background command", "kill"),
            ],
        }
    }

    fn names(entries: Vec<&Entry>) -> Vec<&str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn a_name_loads_that_tool_in_any_case_and_select_loads_several() {
        let s = search();

        assert_eq!(names(s.find("tasklist", 5)), ["TaskList"]);
        assert_eq!(
            names(s.find("select:TaskStop, TaskCreate, Nope", 5)),
            ["TaskStop", "TaskCreate"]
        );
    }

    #[test]
    fn keywords_rank_name_words_above_hints_and_descriptions() {
        let s = search();

        assert_eq!(names(s.find("stop", 5)), ["TaskStop"]);
        assert_eq!(names(s.find("todo", 5)), ["TaskCreate", "TaskList"]);
        assert_eq!(names(s.find("+kill task", 5)), ["TaskStop"]);
        assert!(s.find("weather", 5).is_empty());
    }
}

use std::sync::{Arc, RwLock};

use anyhow::Result;
use gpui_kit::component::input::{CompletionProvider, Rope};
use gpui_kit::*;
use lsp_types::{CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse};
use queryn_core::{SchemaCache, SuggestionKind, suggest_completions};
use uuid::Uuid;

use crate::ui::schema_browser::SchemaBrowserView;

/// Background SQL completion provider backed by `queryn_core::suggest_completions`
/// and the active tab's `(connection_id, database_name)` `SchemaCache`.
pub struct SqlCompletionProvider {
    schema_browser: WeakEntity<SchemaBrowserView>,
    target: Arc<RwLock<Option<(Uuid, String)>>>,
}

impl SqlCompletionProvider {
    pub fn new(
        schema_browser: WeakEntity<SchemaBrowserView>,
        target: Arc<RwLock<Option<(Uuid, String)>>>,
    ) -> Self {
        Self {
            schema_browser,
            target,
        }
    }
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let sql = text.to_string();
        let target = self.target.read().ok().and_then(|g| g.clone());
        let cache_snapshot: Option<SchemaCache> = target.and_then(|(cid, db)| {
            self.schema_browser
                .upgrade()
                .and_then(|sb| sb.read(cx).schema_cache(cid, &db).cloned())
        });

        cx.background_spawn(async move {
            let suggestions = suggest_completions(&sql, offset, cache_snapshot.as_ref());
            let items: Vec<CompletionItem> = suggestions
                .into_iter()
                .take(60)
                .map(|s| {
                    let kind = match s.kind {
                        SuggestionKind::Keyword => CompletionItemKind::KEYWORD,
                        SuggestionKind::Schema => CompletionItemKind::MODULE,
                        SuggestionKind::Table => CompletionItemKind::CLASS,
                        SuggestionKind::Column => CompletionItemKind::FIELD,
                    };
                    CompletionItem {
                        label: s.label,
                        kind: Some(kind),
                        detail: s.detail,
                        ..Default::default()
                    }
                })
                .collect();

            Ok(CompletionResponse::Array(items))
        })
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text == "."
            || new_text
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    }
}

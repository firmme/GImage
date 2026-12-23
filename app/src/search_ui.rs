use super::*;
use crate::SearchToken;
use gimage_core::search::{SearchQuery, TEXT_FIELDS};

const OPTIONS: [&str; 7] = [
    "format",
    "dimensions",
    "size",
    "date",
    "duration",
    "rating",
    "favorite",
];

fn extract(text: &str, complete: bool) -> (String, Vec<SearchToken>) {
    let query = SearchQuery::parse(text);
    let mut tokens = Vec::new();
    let mut remainder = String::new();
    let mut start = 0;
    for (range, _) in query.conditions {
        if !complete && range.end == text.len() {
            continue;
        }
        let syntax = &text[range.clone()];
        let key = syntax.split_once(':').unwrap().0.to_ascii_lowercase();
        let between = &text[start..range.start];
        if !remainder.is_empty() || !between.trim().is_empty() {
            remainder.push_str(between);
        }
        start = range.end;
        if text[start..].starts_with(' ') {
            start += 1;
        }
        tokens.push(SearchToken {
            key: key.into(),
            syntax: syntax.into(),
        });
    }
    remainder.push_str(&text[start..]);
    (remainder, tokens)
}

fn expression(draft: &str, tokens: &[SearchToken]) -> String {
    tokens
        .iter()
        .map(|token| token.syntax.as_str())
        .chain([draft.trim()])
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn publish(app: &App<'_>, draft: &str, tokens: Vec<SearchToken>) -> String {
    let text = expression(draft, &tokens);
    let query = SearchQuery::parse(&text);
    app.set_search_expression(text.as_str().into());
    let mut values = vec![slint::SharedString::default(); OPTIONS.len()];
    for token in &tokens {
        if let Some(index) = OPTIONS.iter().position(|key| token.key == *key) {
            values[index] = token.syntax.split_once(':').unwrap().1.into();
        }
    }
    if app.get_search_text() != draft {
        app.set_search_text(draft.into());
    }
    if !app.get_search_tokens().iter().eq(tokens.iter().cloned()) {
        app.set_search_tokens(ModelRc::new(VecModel::from(tokens)));
    }
    let fields: Vec<_> = TEXT_FIELDS
        .iter()
        .map(|(key, _)| query.has_field(key, true))
        .collect();
    if !app.get_search_fields().iter().eq(fields.iter().copied()) {
        app.set_search_fields(ModelRc::new(VecModel::from(fields)));
    }
    if !app.get_search_values().iter().eq(values.iter().cloned()) {
        app.set_search_values(ModelRc::new(VecModel::from(values)));
    }
    let draft = SearchQuery::parse(draft);
    app.set_search_draft_condition(draft.keywords.is_empty() && !draft.conditions.is_empty());
    app.set_search_active(query.is_active());
    text
}

pub(super) fn restore(app: &App<'_>, expression: &str) {
    let (draft, tokens) = extract(expression, true);
    publish(app, &draft, tokens);
    app.set_search_error("".into());
    app.set_search_edit_key("".into());
    app.set_search_loading(false);
}

fn set_option(tokens: &mut Vec<SearchToken>, key: &str, value: &str) {
    tokens.retain(|token| token.key != key);
    if !value.is_empty() {
        tokens.push(SearchToken {
            key: key.into(),
            syntax: format!("{key}:{value}").into(),
        });
    }
}

fn edit_input(app: &App<'_>, text: &str, complete: bool) -> (String, Vec<SearchToken>) {
    let (draft, new_tokens) = extract(text, complete);
    let mut tokens: Vec<_> = app.get_search_tokens().iter().collect();
    for token in new_tokens {
        if token.key == "in" {
            tokens.retain(|old| old.key != "in");
        }
        if !tokens.contains(&token) {
            tokens.push(token);
        }
    }
    (draft, tokens)
}

impl UiState {
    fn edit_search(&mut self, text: &str, complete: bool) {
        let app = self.ui.global::<App>();
        let (draft, tokens) = edit_input(&app, text, complete);
        app.set_search_error("".into());
        let expression = publish(&app, &draft, tokens);
        self.set_search(expression);
    }

    fn set_search_option(&mut self, key: &str, value: &str) {
        let app = self.ui.global::<App>();
        let date;
        let value = if key == "date" {
            let days = match value {
                "今天" => Some(0),
                "最近 7 天" => Some(6),
                "最近 30 天" => Some(29),
                _ => None,
            };
            if let Some(days) = days {
                let today = time::OffsetDateTime::now_local()
                    .unwrap_or_else(|_| time::OffsetDateTime::now_utc())
                    .date();
                date = format!(
                    "{}{}",
                    if days == 0 { "" } else { ">=" },
                    today - time::Duration::days(days)
                );
                date.as_str()
            } else {
                value
            }
        } else {
            value
        };
        let formatted;
        let value = if matches!(key, "format" | "dimensions" | "rating") && value.contains(',') {
            formatted = value
                .split(',')
                .map(str::trim)
                .collect::<Vec<_>>()
                .join(",");
            formatted.as_str()
        } else {
            value.trim()
        };
        if !value.is_empty() {
            let syntax = format!("{key}:{value}");
            let query = SearchQuery::parse(&syntax);
            if !query
                .conditions
                .first()
                .is_some_and(|(range, _)| range.end == syntax.len())
            {
                app.set_search_error("无法识别这个筛选值，请参照输入框中的格式。".into());
                return;
            }
        }
        let (draft, mut tokens) = edit_input(&app, app.get_search_text().as_str(), true);
        set_option(&mut tokens, key, value);
        app.set_search_error("".into());
        let expression = publish(&app, &draft, tokens);
        self.set_search(expression);
    }

    fn toggle_search_field(&mut self, index: usize) {
        let app = self.ui.global::<App>();
        let mut selected: Vec<_> = app.get_search_fields().iter().collect();
        let Some(field) = selected.get_mut(index) else {
            return;
        };
        *field = !*field;
        let fields: Vec<_> = TEXT_FIELDS
            .iter()
            .zip(selected)
            .filter_map(|((key, _), selected)| selected.then_some(*key))
            .collect();
        if !fields.is_empty() {
            let value = if fields.len() == TEXT_FIELDS.len() {
                String::new()
            } else {
                fields.join(",")
            };
            self.set_search_option("in", &value);
        }
    }

    fn toggle_search_preset(&mut self, key: &str, preset: &str) {
        let app = self.ui.global::<App>();
        let Some(index) = OPTIONS.iter().position(|option| *option == key) else {
            return;
        };
        let current = app.get_search_values().row_data(index).unwrap_or_default();
        let mut values: Vec<_> = current
            .split(',')
            .filter(|value| !value.is_empty())
            .filter(|value| key != "rating" || value.parse::<u8>().is_ok())
            .collect();
        if let Some(index) = values
            .iter()
            .position(|value| value.eq_ignore_ascii_case(preset))
        {
            values.remove(index);
        } else {
            values.push(preset);
        }
        self.set_search_option(key, &values.join(","));
    }

    pub(super) fn show_search_hits(&self, id: i32) {
        let app = self.ui.global::<App>();
        if app.get_search_hit_id() != id
            || self.browser.query_pending
            || self.browser.pending_reload.is_some()
            || self.entry_index(i64::from(id)).is_none()
        {
            return;
        }
        if let Some(session) = self.core.current_session()
            && let Ok(text) = self
                .core
                .read_catalog_for(&session)
                .search_hits(i64::from(id), &session.filter)
        {
            app.set_search_hit_text(text.into());
        }
    }

    fn remove_search_token(&mut self, index: i32) {
        let app = self.ui.global::<App>();
        let mut tokens: Vec<_> = app.get_search_tokens().iter().collect();
        let mut draft = app.get_search_text().to_string();
        if index < 0 {
            tokens.clear();
            draft = extract(&draft, true).0;
        } else if (index as usize) < tokens.len() {
            tokens.remove(index as usize);
        }
        app.set_search_error("".into());
        let expression = publish(&app, &draft, tokens);
        self.set_search(expression);
    }
}

pub(super) fn wire(ui: &MainWindow, queue: ActionQueue) {
    let app = ui.global::<App>();
    let actions = Rc::clone(&queue);
    app.on_search_changed(move |text, complete| {
        push(&actions, move |s| s.edit_search(text.as_str(), complete));
    });
    let actions = Rc::clone(&queue);
    app.on_search_condition(move |key, value| {
        push(&actions, move |s| {
            s.set_search_option(key.as_str(), value.as_str())
        });
    });
    let actions = Rc::clone(&queue);
    app.on_search_toggle_preset(move |key, preset| {
        push(&actions, move |s| {
            s.toggle_search_preset(key.as_str(), preset.as_str())
        });
    });
    app.on_search_preset_active(|_, preset, current| {
        current
            .split(',')
            .any(|value| value.eq_ignore_ascii_case(preset.as_str()))
    });
    let actions = Rc::clone(&queue);
    app.on_search_hover(move |id| push(&actions, move |s| s.show_search_hits(id)));
    let actions = Rc::clone(&queue);
    app.on_search_field(move |index| {
        push(&actions, move |s| s.toggle_search_field(index as usize))
    });
    app.on_search_remove(move |index| push(&queue, move |s| s.remove_search_token(index)));
}

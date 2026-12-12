//! A small form widget: text, choices and checkboxes.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use zeroize::Zeroizing;

/// Single-line text editor.
#[derive(Default, Clone)]
pub struct TextInput {
    text: Zeroizing<String>,
    /// In characters.
    pub cursor: usize,
}

impl TextInput {
    pub fn new(text: &str) -> Self {
        Self { text: Zeroizing::new(text.to_owned()), cursor: text.chars().count() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    fn byte(&self, char_index: usize) -> usize {
        self.text.char_indices().nth(char_index).map_or(self.text.len(), |(i, _)| i)
    }

    pub fn insert(&mut self, s: &str) {
        // Pasted secrets and paths often end with a newline.
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        let at = self.byte(self.cursor);
        self.text.insert_str(at, &s);
        self.cursor += s.chars().count();
    }

    /// Returns false for keys that are not about editing.
    pub fn on_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let len = self.text.chars().count();
        match key.code {
            KeyCode::Char('u') if ctrl => *self = Self::default(),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = len,
            KeyCode::Char(c) if !ctrl => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                let at = self.byte(self.cursor);
                self.text.remove(at);
            }
            KeyCode::Delete if self.cursor < len => {
                let at = self.byte(self.cursor);
                self.text.remove(at);
            }
            KeyCode::Backspace | KeyCode::Delete => {}
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(len),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = len,
            _ => return false,
        }
        true
    }
}

#[derive(Clone)]
pub enum Input {
    Text { input: TextInput, secret: bool },
    Choice { options: &'static [&'static str], selected: usize },
    Check(bool),
}

#[derive(Clone)]
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    pub input: Input,
    /// Shown only when the choice field `.0` has option `.1` selected.
    pub only_if: Option<(&'static str, usize)>,
}

#[derive(Clone, Default)]
pub struct Form {
    pub title: &'static str,
    pub fields: Vec<Field>,
    pub focus: usize,
    pub error: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FormEvent {
    Nothing,
    Submit,
    Cancel,
}

impl Form {
    pub fn new(title: &'static str) -> Self {
        Self { title, ..Self::default() }
    }

    fn push(mut self, key: &'static str, label: &'static str, hint: &'static str, input: Input) -> Self {
        self.fields.push(Field { key, label, hint, input, only_if: None });
        self
    }

    pub fn text(self, key: &'static str, label: &'static str, hint: &'static str, value: &str) -> Self {
        self.push(key, label, hint, Input::Text { input: TextInput::new(value), secret: false })
    }

    pub fn secret(self, key: &'static str, label: &'static str, hint: &'static str) -> Self {
        self.push(key, label, hint, Input::Text { input: TextInput::default(), secret: true })
    }

    pub fn choice(
        self,
        key: &'static str,
        label: &'static str,
        options: &'static [&'static str],
        selected: usize,
    ) -> Self {
        self.push(key, label, "", Input::Choice { options, selected })
    }

    pub fn check(self, key: &'static str, label: &'static str, hint: &'static str, on: bool) -> Self {
        self.push(key, label, hint, Input::Check(on))
    }

    /// Makes the last added field conditional.
    pub fn only_if(mut self, key: &'static str, option: usize) -> Self {
        if let Some(f) = self.fields.last_mut() {
            f.only_if = Some((key, option));
        }
        self
    }

    fn field(&self, key: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.key == key)
    }

    /// Trimmed value of a text field.
    pub fn value(&self, key: &str) -> &str {
        match self.field(key).map(|f| &f.input) {
            Some(Input::Text { input, .. }) => input.text().trim(),
            _ => "",
        }
    }

    pub fn selected(&self, key: &str) -> usize {
        match self.field(key).map(|f| &f.input) {
            Some(Input::Choice { selected, .. }) => *selected,
            _ => 0,
        }
    }

    pub fn checked(&self, key: &str) -> bool {
        matches!(self.field(key).map(|f| &f.input), Some(Input::Check(true)))
    }

    pub fn set_text(&mut self, key: &str, value: &str) {
        if let Some(Input::Text { input, .. }) = self.fields.iter_mut().find(|f| f.key == key).map(|f| &mut f.input) {
            *input = TextInput::new(value);
        }
    }

    pub fn focus_on(&mut self, key: &str) {
        self.focus = self.fields.iter().position(|f| f.key == key).unwrap_or(0);
    }

    pub fn is_visible(&self, f: &Field) -> bool {
        f.only_if.is_none_or(|(key, option)| self.selected(key) == option)
    }

    fn move_focus(&mut self, forward: bool) {
        let n = self.fields.len();
        for _ in 0..n {
            self.focus = if forward { (self.focus + 1) % n } else { (self.focus + n - 1) % n };
            if self.is_visible(&self.fields[self.focus]) {
                return;
            }
        }
    }

    pub fn paste(&mut self, s: &str) {
        if let Some(Input::Text { input, .. }) = self.fields.get_mut(self.focus).map(|f| &mut f.input) {
            input.insert(s);
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) -> FormEvent {
        match key.code {
            KeyCode::Esc => return FormEvent::Cancel,
            KeyCode::Enter => return FormEvent::Submit,
            KeyCode::Tab | KeyCode::Down => self.move_focus(true),
            KeyCode::BackTab | KeyCode::Up => self.move_focus(false),
            _ => match self.fields.get_mut(self.focus).map(|f| &mut f.input) {
                Some(Input::Text { input, .. }) => {
                    input.on_key(key);
                }
                Some(Input::Choice { options, selected }) => match key.code {
                    KeyCode::Right | KeyCode::Char(' ') => *selected = (*selected + 1) % options.len(),
                    KeyCode::Left => *selected = (*selected + options.len() - 1) % options.len(),
                    _ => {}
                },
                Some(Input::Check(on)) if matches!(key.code, KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right) => {
                    *on = !*on;
                }
                _ => {}
            },
        }
        FormEvent::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_polish_text() {
        let mut t = TextInput::new("Łódź");
        t.on_key(KeyCode::Left.into());
        t.on_key(KeyCode::Backspace.into());
        t.insert("x\n");
        assert_eq!(t.text(), "Łóxź");
    }

    #[test]
    fn focus_skips_hidden_fields() {
        let mut f = Form::new("t")
            .choice("m", "Method", &["a", "b"], 0)
            .text("only_b", "B", "", "")
            .only_if("m", 1)
            .text("last", "Last", "", "");
        f.on_key(KeyCode::Tab.into());
        assert_eq!(f.fields[f.focus].key, "last");
        f.focus = 0;
        f.on_key(KeyCode::Right.into());
        f.on_key(KeyCode::Tab.into());
        assert_eq!(f.fields[f.focus].key, "only_b");
        assert_eq!(f.on_key(KeyCode::Enter.into()), FormEvent::Submit);
    }
}

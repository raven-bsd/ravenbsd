// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::collections::BTreeSet;

use crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui_glamour::widgets::{
    checkbox::Model as CheckboxModel,
    passwordinput::Model as PasswordModel,
    radiogroup::{Model as RadioModel, Orientation},
    textarea::Model as TextAreaModel,
    textinput::Model as TextInputModel,
};
use raven_setup::session::{ViewNode, ViewNodeKind};
use raven_setup::wire::{ErrorCode, ProtocolError};
use serde_json::{Map, Number, Value, json};

pub use raven_setup::sdk::{
    ABILITIES_EXTENSION, APPLY_ACTION_EXTENSION, BINDING_EXTENSION, CHOICE_LIST_EXTENSION,
    DELETE_EXTENSION, DIALOG_CANCEL_EXTENSION, DROPDOWN_EXTENSION, DROPDOWN_FEATURE,
    EPHEMERAL_EXTENSION, IMMEDIATE_ACTION_EXTENSION, INLINE_ACTION_EXTENSION, OPTIONS_EXTENSION,
    PICKER_EXTENSION, RESULT_FORMAT_EXTENSION, SELECTION_EXTENSION, SPACING_EXTENSION,
    TABLE_FILL_EXTENSION, TABS_EXTENSION, TONE_EXTENSION,
};

/// Field-to-capability binding (`x-setup-binding`).
#[derive(Clone, Debug, PartialEq)]
pub struct FieldBinding {
    pub capability: String,
    pub argument: String,
    pub base: Map<String, Value>,
}

impl FieldBinding {
    /// Read a binding from a view node extension.
    pub fn from_node(node: &ViewNode) -> Option<Self> {
        let value = node.extensions.get(BINDING_EXTENSION)?;
        let capability = value.get("capability")?.as_str()?.to_owned();
        let argument = value.get("argument")?.as_str()?.to_owned();
        let base = value
            .get("base")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        Some(Self {
            capability,
            argument,
            base,
        })
    }

    /// Merge the base arguments with this field's value.
    pub fn arguments(&self, value: Value) -> Value {
        let mut args = self.base.clone();
        args.insert(self.argument.clone(), value);
        Value::Object(args)
    }
}

/// Choice option source binding (`x-setup-options`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionsBinding {
    pub capability: String,
    pub result_path: String,
}

impl OptionsBinding {
    /// Read an options source from a view node extension.
    pub fn from_node(node: &ViewNode) -> Option<Self> {
        let value = node.extensions.get(OPTIONS_EXTENSION)?;
        let capability = value.get("capability")?.as_str()?.to_owned();
        let result_path = value
            .get("result_path")
            .or_else(|| value.get("path"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        Some(Self {
            capability,
            result_path,
        })
    }
}

/// Optional local field picker metadata (`x-setup-picker`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerBinding {
    pub kind: String,
    pub date_field: String,
    pub time_field: String,
    pub context_field: Option<String>,
    pub today: Option<String>,
}

impl PickerBinding {
    /// Read picker metadata from a view node extension.
    pub fn from_node(node: &ViewNode) -> Option<Self> {
        let value = node.extensions.get(PICKER_EXTENSION)?;
        let kind = value.get("kind")?.as_str()?.to_owned();
        if kind != "datetime" {
            return None;
        }
        let date_field = value.get("date_field")?.as_str()?.to_owned();
        let time_field = value.get("time_field")?.as_str()?.to_owned();
        let context_field = value
            .get("context_field")
            .and_then(Value::as_str)
            .filter(|field| !field.is_empty())
            .map(str::to_owned);
        let today = value
            .get("today")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Some(Self {
            kind,
            date_field,
            time_field,
            context_field,
            today,
        })
    }
}

/// How a query result should be presented by the frontend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResultFormat {
    /// Indented JSON or preformatted text.
    #[default]
    Plain,
    /// Markdown rendered in a dark scrollable document overlay.
    Markdown,
}

impl ResultFormat {
    /// Parse a `x-setup-result-format` value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "plain" | "text" => Some(Self::Plain),
            "markdown" | "md" => Some(Self::Markdown),
            _ => None,
        }
    }

    /// Read the format extension from an action node.
    pub fn from_node(node: &ViewNode) -> Self {
        node.extensions
            .get(RESULT_FORMAT_EXTENSION)
            .and_then(Value::as_str)
            .and_then(Self::parse)
            .unwrap_or_default()
    }
}

/// Selectable table/list binding (`x-setup-selection`).
#[derive(Clone, Debug, PartialEq)]
pub struct SelectionBinding {
    pub capability: Option<String>,
    pub argument: String,
    pub base: Map<String, Value>,
    pub key_column: usize,
    pub selected: Option<String>,
    pub info_capability: Option<String>,
    pub info_argument: String,
    pub info_format: ResultFormat,
    pub ephemeral: bool,
}

impl SelectionBinding {
    /// Read a selection binding from a table or list node extension.
    pub fn from_node(node: &ViewNode) -> Option<Self> {
        let value = node.extensions.get(SELECTION_EXTENSION)?;
        let object = value.as_object()?;
        let capability = object
            .get("capability")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let argument = object
            .get("argument")
            .and_then(Value::as_str)
            .unwrap_or("name")
            .to_owned();
        let base = object
            .get("base")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let key_column = object
            .get("key_column")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let selected = object.get("selected").map(|value| match value {
            Value::String(text) => text.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        });
        let info_capability = object
            .get("info_capability")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let info_argument = object
            .get("info_argument")
            .or_else(|| object.get("argument"))
            .and_then(Value::as_str)
            .unwrap_or("name")
            .to_owned();
        let info_format = object
            .get("info_format")
            .and_then(Value::as_str)
            .and_then(ResultFormat::parse)
            .unwrap_or_default();
        let ephemeral = object
            .get("ephemeral")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        Some(Self {
            capability,
            argument,
            base,
            key_column,
            selected,
            info_capability,
            info_argument,
            info_format,
            ephemeral,
        })
    }

    /// Merge the base arguments with one selected key.
    pub fn arguments(&self, argument: &str, key: String) -> Value {
        let mut args = self.base.clone();
        args.insert(argument.to_owned(), Value::String(key));
        Value::Object(args)
    }
}

/// Simple field value kind for presentation-neutral code.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    Text(String),
    Bool(bool),
}

/// Stateful glamour input control for one form field.
pub enum FieldControl {
    Slider {
        slider: ratatui_glamour::widgets::slider::Model,
    },
    Text {
        input: TextInputModel,
    },
    Secret {
        input: PasswordModel,
    },
    Multiline {
        input: TextAreaModel,
    },
    Numeric {
        input: TextInputModel,
    },
    Boolean {
        checkbox: CheckboxModel,
    },
    Choice {
        radio: RadioModel,
    },
    ChoiceList {
        options: Vec<String>,
        selected: usize,
    },
    Dropdown {
        options: Vec<String>,
        selected: usize,
        highlight: usize,
        open: bool,
    },
    Json {
        input: TextAreaModel,
    },
}

fn textinput(value: &str) -> TextInputModel {
    let mut input = TextInputModel::new();
    input.prompt.clear();
    input.show_suggestions = false;
    input.set_value(value);
    input
}

fn textarea(value: &str) -> TextAreaModel {
    let mut input = TextAreaModel::new();
    input.show_line_numbers = false;
    input.search_enabled = false;
    input.set_value(value);
    input
}

fn value_as_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

impl FieldControl {
    /// Build a control for an editable view node.
    pub fn from_node(node: &ViewNode, options: &[String]) -> Option<Self> {
        let text = value_as_string(node.value.as_ref());
        match node.kind {
            ViewNodeKind::Text => Some(Self::Text {
                input: textinput(&text),
            }),
            ViewNodeKind::Secret => {
                let mut input = PasswordModel::new();
                input.set_prompt("");
                input.set_value(&text);
                Some(Self::Secret { input })
            }
            ViewNodeKind::Multiline => Some(Self::Multiline {
                input: textarea(&text),
            }),
            ViewNodeKind::Numeric
                if node
                    .extensions
                    .contains_key(raven_setup::sdk::view::SLIDER_EXTENSION) =>
            {
                let (spec, value) = raven_setup::sdk::view::Slider::from_node(node).ok()?;
                let mut slider =
                    ratatui_glamour::widgets::slider::Model::new(spec.min, spec.max, value);
                slider.set_step(spec.step);
                slider.suffix = spec.suffix;
                slider.vertical =
                    node.extensions[raven_setup::sdk::view::SLIDER_EXTENSION]["vertical"] == true;
                Some(Self::Slider { slider })
            }
            ViewNodeKind::Numeric => Some(Self::Numeric {
                input: textinput(&text),
            }),
            ViewNodeKind::Boolean => {
                let checked = match node.value.as_ref() {
                    Some(Value::Bool(flag)) => *flag,
                    Some(Value::String(flag)) => matches!(flag.as_str(), "true" | "on" | "1"),
                    Some(Value::Number(number)) => number.as_i64().unwrap_or(0) != 0,
                    _ => false,
                };
                let mut checkbox = CheckboxModel::new("");
                checkbox.label_gap = 0;
                checkbox.symbol_width = 1;
                checkbox.checked_symbol = "☑".to_string();
                checkbox.unchecked_symbol = "☐".to_string();
                checkbox.checked = checked;
                Some(Self::Boolean { checkbox })
            }
            ViewNodeKind::Choice => {
                if options.is_empty() {
                    // Safe fallback: a choice without declared options remains a typed field.
                    Some(Self::Text {
                        input: textinput(&text),
                    })
                } else if node
                    .extensions
                    .get(CHOICE_LIST_EXTENSION)
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    let selected = options
                        .iter()
                        .position(|option| option == &text)
                        .unwrap_or(0);
                    Some(Self::ChoiceList {
                        options: options.to_vec(),
                        selected,
                    })
                } else if node
                    .extensions
                    .get(DROPDOWN_EXTENSION)
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    let selected = options
                        .iter()
                        .position(|option| option == &text)
                        .unwrap_or(0);
                    Some(Self::Dropdown {
                        options: options.to_vec(),
                        selected,
                        highlight: selected,
                        open: false,
                    })
                } else {
                    let mut radio = RadioModel::new(options.to_vec());
                    radio.orientation = Orientation::Vertical;
                    radio.option_gap = 2;
                    radio.symbol_width = 1;
                    radio.label_gap = 2;
                    radio.checked_symbol = "▣".to_string();
                    radio.unchecked_symbol = "☐".to_string();
                    if let Some(index) = options.iter().position(|option| option == &text) {
                        radio.select(index);
                    }
                    Some(Self::Choice { radio })
                }
            }
            _ => None,
        }
    }

    /// Build a JSON textarea control.
    pub fn json(value: &Value) -> Self {
        let text = match value {
            Value::Null => String::new(),
            other => serde_json::to_string(other).unwrap_or_default(),
        };
        Self::Json {
            input: textarea(&text),
        }
    }

    /// Current value as text.
    pub fn text(&self) -> String {
        match self {
            Self::Text { input } | Self::Numeric { input } => input.value(),
            Self::Slider { slider } => slider.value().to_string(),
            Self::Secret { input } => input.value(),
            Self::Multiline { input } | Self::Json { input } => input.value(),
            Self::Boolean { checkbox } => checkbox.checked.to_string(),
            Self::Choice { radio } => radio
                .options
                .get(radio.selected)
                .cloned()
                .unwrap_or_default(),
            Self::ChoiceList { options, selected } => {
                options.get(*selected).cloned().unwrap_or_default()
            }
            Self::Dropdown {
                options, selected, ..
            } => options.get(*selected).cloned().unwrap_or_default(),
        }
    }

    /// Replace the current text.
    pub fn set_text(&mut self, value: &str) {
        match self {
            Self::Text { input } | Self::Numeric { input } => input.set_value(value),
            Self::Slider { slider } => {
                if let Ok(value) = value.parse() {
                    slider.set_value(value);
                }
            }
            Self::Secret { input } => input.set_value(value),
            Self::Multiline { input } | Self::Json { input } => input.set_value(value),
            Self::Boolean { checkbox } => {
                checkbox.checked = matches!(value, "true" | "on" | "1");
            }
            Self::Choice { radio } => {
                if let Some(index) = radio.options.iter().position(|option| option == value) {
                    radio.select(index);
                }
            }
            Self::ChoiceList { options, selected } => {
                if let Some(index) = options.iter().position(|option| option == value) {
                    *selected = index;
                }
            }
            Self::Dropdown {
                options,
                selected,
                highlight,
                ..
            } => {
                if let Some(index) = options.iter().position(|option| option == value) {
                    *selected = index;
                    *highlight = index;
                }
            }
        }
    }

    /// Current boolean value.
    pub fn bool_value(&self) -> bool {
        match self {
            Self::Boolean { checkbox } => checkbox.checked,
            _ => false,
        }
    }

    /// Replace the boolean value.
    pub fn set_bool(&mut self, value: bool) {
        if let Self::Boolean { checkbox } = self {
            checkbox.checked = value;
        }
    }

    /// Selected choice option.
    pub fn choice_value(&self) -> String {
        match self {
            Self::Choice { radio } => radio
                .options
                .get(radio.selected)
                .cloned()
                .unwrap_or_default(),
            Self::ChoiceList { .. } | Self::Dropdown { .. } => self.text(),
            _ => self.text(),
        }
    }

    /// Available choice options.
    pub fn options(&self) -> Vec<String> {
        match self {
            Self::Choice { radio } => radio.options.clone(),
            Self::ChoiceList { options, .. } => options.clone(),
            Self::Dropdown { options, .. } => options.clone(),
            _ => Vec::new(),
        }
    }

    /// Select one choice option by index.
    pub fn select(&mut self, index: usize) {
        match self {
            Self::Choice { radio } => radio.select(index),
            Self::ChoiceList { options, selected } if index < options.len() => {
                *selected = index;
            }
            Self::Dropdown {
                options,
                selected,
                highlight,
                ..
            } if index < options.len() => {
                *selected = index;
                *highlight = index;
            }
            _ => {}
        }
    }

    /// Selected choice index.
    pub fn selected(&self) -> usize {
        match self {
            Self::Choice { radio } => radio.selected,
            Self::ChoiceList { selected, .. } => *selected,
            Self::Dropdown { selected, .. } => *selected,
            _ => 0,
        }
    }

    /// Whether this control is a collapsed/expanded dropdown.
    pub fn is_dropdown(&self) -> bool {
        matches!(self, Self::Dropdown { .. })
    }

    /// Open the dropdown list, if this is a dropdown.
    pub fn open_dropdown(&mut self) {
        if let Self::Dropdown {
            selected,
            highlight,
            open,
            ..
        } = self
        {
            *highlight = *selected;
            *open = true;
        }
    }

    /// Close the dropdown list without changing the selection.
    pub fn close_dropdown(&mut self) {
        if let Self::Dropdown { open, .. } = self {
            *open = false;
        }
    }

    /// Whether this dropdown is currently expanded.
    pub fn dropdown_open(&self) -> bool {
        matches!(self, Self::Dropdown { open: true, .. })
    }

    /// Move the highlighted dropdown option.
    pub fn move_dropdown_highlight(&mut self, delta: isize) {
        if let Self::Dropdown {
            options,
            highlight,
            open: true,
            ..
        } = self
        {
            let len = options.len();
            if len == 0 {
                return;
            }
            *highlight = (*highlight as isize + delta).rem_euclid(len as isize) as usize;
        }
    }

    /// Commit the highlighted dropdown option and close the list.
    pub fn confirm_dropdown(&mut self) -> bool {
        if let Self::Dropdown {
            selected,
            highlight,
            open,
            ..
        } = self
        {
            if !*open {
                return false;
            }
            *selected = *highlight;
            *open = false;
            true
        } else {
            false
        }
    }

    /// Focus the underlying widget.
    pub fn focus(&mut self) {
        match self {
            Self::Text { input } | Self::Numeric { input } => input.focus(),
            Self::Slider { .. } => {}
            Self::Secret { input } => input.focus(),
            Self::Multiline { input } | Self::Json { input } => input.focus(),
            Self::Boolean { .. }
            | Self::Choice { .. }
            | Self::ChoiceList { .. }
            | Self::Dropdown { .. } => {}
        }
    }

    /// Blur the underlying widget.
    pub fn blur(&mut self) {
        match self {
            Self::Text { input } | Self::Numeric { input } => input.blur(),
            Self::Slider { .. } => {}
            Self::Secret { input } => input.blur(),
            Self::Multiline { input } | Self::Json { input } => input.blur(),
            Self::Boolean { .. }
            | Self::Choice { .. }
            | Self::ChoiceList { .. }
            | Self::Dropdown { .. } => {}
        }
    }

    /// Forward an editing key to the underlying widget.
    pub fn handle_key(&mut self, key: &KeyEvent) -> bool {
        match self {
            Self::Text { input } | Self::Numeric { input } => input.handle_key(key),
            Self::Slider { slider } => return slider.handle_key(key),
            Self::Secret { input } => input.handle_key(key),
            Self::Multiline { input } | Self::Json { input } => input.handle_key(key),
            Self::Boolean { checkbox } => return checkbox.handle_key(key),
            Self::Choice { radio } => return radio.handle_key(key),
            Self::ChoiceList { .. } => return true,
            Self::Dropdown { .. } => return true,
        }
        true
    }

    /// Approximate rendered height at a given width.
    pub fn height(&self, width: u16) -> u16 {
        match self {
            Self::Choice { radio } => radio.options.len().max(1) as u16,
            Self::ChoiceList { options, .. } => options.len().max(1) as u16,
            Self::Dropdown { options, open, .. } => {
                1 + if *open { options.len() as u16 } else { 0 }
            }
            Self::Multiline { input } | Self::Json { input } => {
                let _ = width;
                input.line_count().max(1) as u16
            }
            _ => 1,
        }
    }

    /// Render the control into a buffer (without the label).
    pub fn render(&mut self, area: Rect, buf: &mut ratatui::buffer::Buffer) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        match self {
            Self::Text { input } | Self::Numeric { input } => {
                input.set_width(area.width as usize);
                input.render(area, buf);
            }
            Self::Secret { input } => {
                input.set_width(area.width as usize);
                buf.set_line(area.x, area.y, &input.view(), area.width);
            }
            Self::Multiline { input } | Self::Json { input } => {
                input.set_width(area.width as usize);
                input.set_height(area.height as usize);
                input.render(area, buf);
            }
            Self::Boolean { checkbox } => checkbox.render(area, buf),
            Self::Slider { slider } => slider.render(area, buf),
            Self::Choice { radio } => radio.render(area, buf),
            Self::ChoiceList { .. } => {
                let _ = area;
                let _ = buf;
            }
            Self::Dropdown { .. } => {
                // Page rendering draws the themed dropdown with the surrounding theme and
                // ASCII mode; this fallback keeps the control usable in generic forms.
                let text = self.text();
                buf.set_stringn(
                    area.x,
                    area.y,
                    format!("[ {text} ]"),
                    area.width as usize,
                    ratatui::style::Style::default(),
                );
            }
        }
    }
}

/// One interactive field from a declarative view.
pub struct FormField {
    /// Optional inline action rendered beside this slider.
    pub slider_action: Option<(String, String)>,
    pub node_id: String,
    pub kind: ViewNodeKind,
    pub label: String,
    pub help: Option<String>,
    pub binding: Option<FieldBinding>,
    pub options_binding: Option<OptionsBinding>,
    pub control: FieldControl,
    pub schema: Option<Value>,
    pub error: Option<String>,
}

impl FormField {
    /// Build an editable field from a view node.
    pub fn from_node(node: &ViewNode, options: &[String]) -> Option<Self> {
        let control = FieldControl::from_node(node, options)?;
        let slider_action = match (&control, node.children.as_slice()) {
            (FieldControl::Slider { .. }, [child])
                if child.kind == ViewNodeKind::Action
                    && child.extensions.contains_key(INLINE_ACTION_EXTENSION) =>
            {
                Some((
                    child.id.clone(),
                    child
                        .label
                        .clone()
                        .or_else(|| child.title.clone())
                        .unwrap_or_else(|| child.id.clone()),
                ))
            }
            _ => None,
        };
        let label = node
            .label
            .clone()
            .or_else(|| node.title.clone())
            .unwrap_or_else(|| node.id.clone());
        Some(Self {
            slider_action,
            node_id: node.id.clone(),
            kind: node.kind,
            label,
            help: node.help.clone(),
            binding: FieldBinding::from_node(node),
            options_binding: OptionsBinding::from_node(node),
            control,
            schema: None,
            error: None,
        })
    }

    /// Current presentation-neutral value.
    pub fn value(&self) -> FieldValue {
        match self.kind {
            ViewNodeKind::Boolean => FieldValue::Bool(self.control.bool_value()),
            _ => FieldValue::Text(self.control.text()),
        }
    }

    fn property_schema(&self) -> Option<&Value> {
        let schema = self.schema.as_ref()?;
        let binding = self.binding.as_ref()?;
        property_schema(schema, &binding.argument)
    }

    fn schema_error_prefix(&self) -> String {
        self.binding
            .as_ref()
            .map(|binding| binding.argument.clone())
            .unwrap_or_else(|| self.label.clone())
    }

    /// Validate and convert the field to a JSON value.
    pub fn validate_value(&mut self) -> Result<Value, String> {
        self.error = None;
        let result = self.convert_value();
        if let Err(message) = &result {
            self.error = Some(message.clone());
        }
        result
    }

    fn convert_value(&self) -> Result<Value, String> {
        let schema = self.property_schema();
        let value = match self.kind {
            ViewNodeKind::Boolean => json!(self.control.bool_value()),
            ViewNodeKind::Numeric => {
                let text = self.control.text();
                let trimmed = text.trim();
                let integer = schema
                    .and_then(|schema| schema.get("type"))
                    .and_then(Value::as_str)
                    .is_some_and(|kind| kind == "integer");
                if trimmed.is_empty() {
                    return Err(format!("{}: must be a number", self.schema_error_prefix()));
                }
                if integer {
                    let number = trimmed.parse::<i64>().map_err(|_| {
                        format!("{}: must be an integer", self.schema_error_prefix())
                    })?;
                    json!(number)
                } else {
                    let number = trimmed
                        .parse::<f64>()
                        .map_err(|_| format!("{}: must be a number", self.schema_error_prefix()))?;
                    let number = Number::from_f64(number).ok_or_else(|| {
                        format!("{}: must be a finite number", self.schema_error_prefix())
                    })?;
                    Value::Number(number)
                }
            }
            ViewNodeKind::Choice => {
                let value = self.control.choice_value();
                if !self.control.options().is_empty() && value.is_empty() {
                    return Err(format!(
                        "{}: must select an option",
                        self.schema_error_prefix()
                    ));
                }
                Value::String(value)
            }
            ViewNodeKind::Multiline => Value::String(self.control.text()),
            ViewNodeKind::Text | ViewNodeKind::Secret => Value::String(self.control.text()),
            _ => return Err("field kind is not editable".to_owned()),
        };
        validate_json_value(schema, &value)
            .map_err(|message| format!("{}: {message}", self.schema_error_prefix()))?;
        Ok(value)
    }

    /// Validate the field and return its bound capability invocation, if any.
    pub fn commit_arguments(&mut self) -> Result<Option<(String, Value)>, String> {
        let value = self.validate_value()?;
        let Some(binding) = self.binding.clone() else {
            return Ok(None);
        };
        Ok(Some((binding.capability.clone(), binding.arguments(value))))
    }
}

/// Input kind derived from a JSON Schema property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaKind {
    Text,
    Boolean,
    Integer,
    Number,
    Enum(Vec<String>),
    Json,
}

/// One schema-derived form field.
pub struct SchemaField {
    pub name: String,
    pub title: String,
    pub description: Option<String>,
    pub required: bool,
    pub kind: SchemaKind,
    pub control: FieldControl,
    pub schema: Value,
    pub error: Option<String>,
}

/// Generic form generated from a capability JSON Schema.
pub struct SchemaForm {
    pub capability: String,
    pub title: String,
    pub fields: Vec<SchemaField>,
    pub error: Option<String>,
}

impl SchemaForm {
    /// Build a form from an object JSON Schema.
    pub fn from_schema(
        capability: impl Into<String>,
        schema: &Value,
    ) -> Result<Self, ProtocolError> {
        let capability = capability.into();
        if let Some(kind) = schema.get("type").and_then(Value::as_str)
            && kind != "object"
        {
            return Err(ProtocolError::new(
                ErrorCode::Usage,
                format!("capability schema for `{capability}` must describe an object"),
            ));
        }
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let required: BTreeSet<String> = schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let mut fields = Vec::with_capacity(properties.len());
        for (name, property) in properties {
            let field_schema = property.clone();
            let title = property
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&name)
                .to_owned();
            let description = property
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let default = property.get("default");
            let enum_values: Option<Vec<String>> = property
                .get("enum")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .map(|value| match value {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        })
                        .collect()
                });
            let property_type = property.get("type").and_then(Value::as_str);
            let kind = if let Some(options) = &enum_values {
                SchemaKind::Enum(options.clone())
            } else {
                match property_type {
                    Some("boolean") => SchemaKind::Boolean,
                    Some("integer") => SchemaKind::Integer,
                    Some("number") => SchemaKind::Number,
                    Some("object" | "array") => SchemaKind::Json,
                    _ => SchemaKind::Text,
                }
            };
            let control = match &kind {
                SchemaKind::Text => FieldControl::Text {
                    input: textinput(default.and_then(Value::as_str).unwrap_or_default()),
                },
                SchemaKind::Boolean => {
                    let mut checkbox = CheckboxModel::new("");
                    checkbox.checked = default.and_then(Value::as_bool).unwrap_or(false);
                    FieldControl::Boolean { checkbox }
                }
                SchemaKind::Integer | SchemaKind::Number => FieldControl::Numeric {
                    input: textinput(
                        &default
                            .map(|value| match value {
                                Value::String(text) => text.clone(),
                                other => other.to_string(),
                            })
                            .unwrap_or_default(),
                    ),
                },
                SchemaKind::Enum(options) => {
                    let mut radio = RadioModel::new(options.clone());
                    radio.orientation = Orientation::Vertical;
                    radio.option_gap = 2;
                    radio.symbol_width = 1;
                    radio.label_gap = 2;
                    radio.checked_symbol = "▣".to_string();
                    radio.unchecked_symbol = "☐".to_string();
                    if let Some(default) = default {
                        let wanted = match default {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        };
                        if let Some(index) = options.iter().position(|option| option == &wanted) {
                            radio.select(index);
                        }
                    }
                    FieldControl::Choice { radio }
                }
                SchemaKind::Json => FieldControl::json(default.unwrap_or(&Value::Null)),
            };
            fields.push(SchemaField {
                name: name.clone(),
                title,
                description,
                required: required.contains(&name),
                kind,
                control,
                schema: field_schema,
                error: None,
            });
        }
        Ok(Self {
            title: schema
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| capability.clone()),
            capability,
            fields,
            error: None,
        })
    }

    /// Replace a text-like field value (also used by scripted tests).
    pub fn set_text(&mut self, name: &str, value: &str) -> bool {
        let Some(field) = self.fields.iter_mut().find(|field| field.name == name) else {
            return false;
        };
        match field.kind {
            SchemaKind::Text | SchemaKind::Integer | SchemaKind::Number | SchemaKind::Json => {
                field.control.set_text(value);
                true
            }
            SchemaKind::Enum(_) => {
                let options = field.control.options();
                if let Some(index) = options.iter().position(|option| option == value) {
                    field.control.select(index);
                    true
                } else {
                    false
                }
            }
            SchemaKind::Boolean => false,
        }
    }

    /// Toggle a boolean field (also used by scripted tests).
    pub fn toggle(&mut self, name: &str) -> bool {
        let Some(field) = self.fields.iter_mut().find(|field| field.name == name) else {
            return false;
        };
        if !matches!(field.kind, SchemaKind::Boolean) {
            return false;
        }
        let value = !field.control.bool_value();
        field.control.set_bool(value);
        true
    }

    /// Select an enum option by index (also used by scripted tests).
    pub fn select_option(&mut self, name: &str, index: usize) -> bool {
        let Some(field) = self.fields.iter_mut().find(|field| field.name == name) else {
            return false;
        };
        let SchemaKind::Enum(options) = &field.kind else {
            return false;
        };
        if index >= options.len() {
            return false;
        }
        field.control.select(index);
        true
    }

    /// Latest error for a field.
    pub fn error_for(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|field| field.name == name)
            .and_then(|field| field.error.as_deref())
    }

    /// Validate all fields and serialize the capability arguments object.
    pub fn validate(&mut self) -> Result<Value, String> {
        self.error = None;
        let mut arguments = Map::new();
        let mut first_error = None;
        for index in 0..self.fields.len() {
            let name = self.fields[index].name.clone();
            let kind = self.fields[index].kind.clone();
            let required = self.fields[index].required;
            let schema = self.fields[index].schema.clone();
            let result: Result<Option<Value>, String> = match &kind {
                SchemaKind::Boolean => {
                    let value = json!(self.fields[index].control.bool_value());
                    validate_json_value(Some(&schema), &value).map(|()| Some(value))
                }
                SchemaKind::Enum(_) => {
                    let value = self.fields[index].control.choice_value();
                    validate_json_value(Some(&schema), &json!(value)).map(|()| Some(json!(value)))
                }
                SchemaKind::Text => {
                    let text = self.fields[index].control.text();
                    if text.trim().is_empty() && !required {
                        Ok(None)
                    } else if text.trim().is_empty() {
                        Err("is required".to_owned())
                    } else {
                        let value = json!(text);
                        validate_json_value(Some(&schema), &value).map(|()| Some(value))
                    }
                }
                SchemaKind::Integer => {
                    let text = self.fields[index].control.text();
                    let trimmed = text.trim();
                    if trimmed.is_empty() && !required {
                        Ok(None)
                    } else if trimmed.is_empty() {
                        Err("is required".to_owned())
                    } else {
                        trimmed
                            .parse::<i64>()
                            .map_err(|_| "must be an integer".to_owned())
                            .and_then(|number| {
                                let value = json!(number);
                                validate_json_value(Some(&schema), &value).map(|()| Some(value))
                            })
                    }
                }
                SchemaKind::Number => {
                    let text = self.fields[index].control.text();
                    let trimmed = text.trim();
                    if trimmed.is_empty() && !required {
                        Ok(None)
                    } else if trimmed.is_empty() {
                        Err("is required".to_owned())
                    } else {
                        trimmed
                            .parse::<f64>()
                            .ok()
                            .and_then(Number::from_f64)
                            .ok_or_else(|| "must be a number".to_owned())
                            .and_then(|number| {
                                let value = Value::Number(number);
                                validate_json_value(Some(&schema), &value).map(|()| Some(value))
                            })
                    }
                }
                SchemaKind::Json => {
                    let text = self.fields[index].control.text();
                    let trimmed = text.trim();
                    if trimmed.is_empty() && !required {
                        Ok(None)
                    } else if trimmed.is_empty() {
                        Err("is required".to_owned())
                    } else {
                        serde_json::from_str::<Value>(trimmed)
                            .map_err(|error| format!("must be valid JSON: {error}"))
                            .and_then(|value| {
                                validate_json_value(Some(&schema), &value).map(|()| Some(value))
                            })
                    }
                }
            };
            match result {
                Ok(Some(value)) => {
                    self.fields[index].error = None;
                    arguments.insert(name, value);
                }
                Ok(None) => {
                    self.fields[index].error = None;
                }
                Err(message) => {
                    self.fields[index].error = Some(message.clone());
                    if first_error.is_none() {
                        let full = format!("{name}: {message}");
                        self.error = Some(full.clone());
                        first_error = Some(full);
                    }
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(Value::Object(arguments)),
        }
    }
}

fn property_schema<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for part in path.split('.') {
        let properties = current.get("properties")?.as_object()?;
        current = properties.get(part)?;
    }
    Some(current)
}

/// Validate one JSON value against the subset of JSON Schema used by forms.
pub fn validate_json_value(schema: Option<&Value>, value: &Value) -> Result<(), String> {
    let Some(schema) = schema else {
        return Ok(());
    };
    if let Some(values) = schema.get("enum").and_then(Value::as_array)
        && !values.contains(value)
    {
        let allowed: Vec<String> = values
            .iter()
            .map(|value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect();
        return Err(format!("must be one of: {}", allowed.join(", ")));
    }
    if let Some(expected) = schema.get("type").and_then(Value::as_str) {
        match expected {
            "string" => {
                let Some(text) = value.as_str() else {
                    return Err("must be a string".to_owned());
                };
                let length = text.chars().count();
                if let Some(min) = schema.get("minLength").and_then(Value::as_u64)
                    && (length as u64) < min
                {
                    return Err(format!("must be at least {min} characters"));
                }
                if let Some(max) = schema.get("maxLength").and_then(Value::as_u64)
                    && (length as u64) > max
                {
                    return Err(format!("must be at most {max} characters"));
                }
            }
            "integer" => {
                if !value.is_i64() && !value.is_u64() {
                    return Err("must be an integer".to_owned());
                }
            }
            "number" => {
                if !value.is_number() {
                    return Err("must be a number".to_owned());
                }
            }
            "boolean" => {
                if !value.is_boolean() {
                    return Err("must be a boolean".to_owned());
                }
            }
            "object" if !value.is_object() => {
                return Err("must be an object".to_owned());
            }
            "array" if !value.is_array() => {
                return Err("must be an array".to_owned());
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "form_ut.rs"]
mod tests;

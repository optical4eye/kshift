use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::io::{self, IsTerminal};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::certificates::{SECONDS_PER_DAY, Status};
use crate::config::{Group, Settings, protected_group};
use crate::kubeconfig::{ContextId, ContextSummary, Sources};
use crate::session::active_selection;
use crate::theme::Palette;

struct Picker<'a> {
    theme: &'static Palette,
    contexts: &'a [ContextSummary],
    config: &'a Sources,
    active: Option<&'a ContextId>,
    duplicates: HashSet<&'a str>,
}

impl<'a> Picker<'a> {
    fn new(
        theme: &'static Palette,
        contexts: &'a [ContextSummary],
        config: &'a Sources,
        active: Option<&'a ContextId>,
    ) -> Self {
        let mut names = HashSet::new();
        let duplicates = contexts
            .iter()
            .map(|context| context.id.name.as_str())
            .filter(|name| !names.insert(*name))
            .collect();
        Self {
            theme,
            contexts,
            config,
            active,
            duplicates,
        }
    }
}

struct ContextGroup<'a> {
    name: &'a str,
    automatic: bool,
    contexts: Vec<&'a ContextSummary>,
}

fn context_groups<'a>(
    groups: &'a [Group],
    contexts: &'a [ContextSummary],
) -> Vec<ContextGroup<'a>> {
    if groups.is_empty() {
        return Vec::new();
    }

    let mut matched = HashSet::new();
    let mut grouped: Vec<_> = groups
        .iter()
        .filter_map(|group| {
            let contexts: Vec<_> = contexts
                .iter()
                .filter(|context| group.matches(&context.id.name))
                .collect();
            matched.extend(contexts.iter().map(|context| &context.id));
            (!contexts.is_empty()).then_some(ContextGroup {
                name: &group.name,
                automatic: false,
                contexts,
            })
        })
        .collect();
    let other: Vec<_> = contexts
        .iter()
        .filter(|context| !matched.contains(&context.id))
        .collect();
    if !other.is_empty() {
        grouped.push(ContextGroup {
            name: "Other",
            automatic: true,
            contexts: other,
        });
    }
    grouped
}

#[derive(Clone, Copy)]
enum Row<'a> {
    Group {
        index: usize,
        name: &'a str,
        automatic: bool,
        count: usize,
        expanded: bool,
    },
    Context(&'a ContextSummary, Option<usize>),
}

impl<'a> Row<'a> {
    fn context(self) -> Option<&'a ContextSummary> {
        match self {
            Self::Context(context, _) => Some(context),
            Self::Group { .. } => None,
        }
    }

    fn group(self) -> Option<usize> {
        match self {
            Self::Group { index, .. } => Some(index),
            Self::Context(_, group) => group,
        }
    }

    fn same_entry(self, other: Self) -> bool {
        self.group() == other.group()
            && self.context().map(|context| &context.id)
                == other.context().map(|context| &context.id)
    }
}

struct Results<'a> {
    count: usize,
    rows: Vec<Row<'a>>,
    pattern: Option<Pattern>,
    positions: Vec<usize>,
    visual_rows: Vec<Option<usize>>,
}

impl<'a> Results<'a> {
    fn new(
        contexts: &'a [ContextSummary],
        groups: &[ContextGroup<'a>],
        collapsed: &HashSet<usize>,
        query: &str,
        matcher: &mut Matcher,
    ) -> Self {
        let pattern = (!query.is_empty()).then(|| {
            Pattern::new(
                query,
                CaseMatching::Ignore,
                Normalization::Smart,
                AtomKind::Fuzzy,
            )
        });
        let searching = pattern.is_some();
        let mut buffer = Vec::new();
        let mut score = |name: &str| {
            pattern
                .as_ref()?
                .score(Utf32Str::new(name, &mut buffer), matcher)
        };
        let scores: HashMap<_, _> = if searching {
            contexts
                .iter()
                .filter_map(|context| score(&context.id.name).map(|score| (&context.id, score)))
                .collect()
        } else {
            HashMap::new()
        };
        let mut rows = Vec::new();
        let sections = groups
            .iter()
            .enumerate()
            .map(Some)
            .chain(groups.is_empty().then_some(None));
        for section in sections {
            let mut candidates = section.map_or_else(
                || contexts.iter().collect(),
                |(_, group)| group.contexts.clone(),
            );
            if searching {
                let group_matches = section.and_then(|(_, group)| score(group.name)).is_some();
                if !group_matches {
                    candidates.retain(|context| scores.contains_key(&context.id));
                }
                candidates.sort_by_cached_key(|context| Reverse(scores.get(&context.id).copied()));
            }
            if candidates.is_empty() {
                continue;
            }
            let parent = if let Some((index, group)) = section {
                let expanded = searching || !collapsed.contains(&index);
                rows.push(Row::Group {
                    index,
                    name: group.name,
                    automatic: group.automatic,
                    count: candidates.len(),
                    expanded,
                });
                if !expanded {
                    continue;
                }
                Some(index)
            } else {
                None
            };
            rows.extend(
                candidates
                    .into_iter()
                    .map(|context| Row::Context(context, parent)),
            );
        }
        let count = if !searching {
            contexts.len()
        } else if groups.is_empty() {
            rows.len()
        } else {
            rows.iter()
                .filter_map(|row| row.context().map(|context| &context.id))
                .collect::<HashSet<_>>()
                .len()
        };
        let mut positions = Vec::with_capacity(rows.len());
        let mut visual_rows = Vec::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            if index > 0 && matches!(row, Row::Group { .. }) {
                visual_rows.push(None);
            }
            positions.push(visual_rows.len());
            visual_rows.push(Some(index));
        }
        Self {
            count,
            rows,
            pattern,
            positions,
            visual_rows,
        }
    }

    fn selection(&self, previous: Option<Row<'_>>, searching: bool) -> Option<usize> {
        if let Some(previous) = previous {
            if let Some(index) = self.rows.iter().position(|row| row.same_entry(previous)) {
                return Some(index);
            }
            if let Some(context) = previous.context()
                && let Some(index) = self.rows.iter().position(|row| {
                    row.context()
                        .is_some_and(|visible| visible.id == context.id)
                })
            {
                return Some(index);
            }
            if !searching
                && let Some(index) = self.rows.iter().position(|row| {
                    matches!(row, Row::Group { .. }) && row.group() == previous.group()
                })
            {
                return Some(index);
            }
        }
        self.rows
            .iter()
            .position(|row| row.context().is_some())
            .or_else(|| (!searching && !self.rows.is_empty()).then_some(0))
    }
}

pub fn pick_context() -> io::Result<Option<ContextId>> {
    Ok(pick_with_settings(&Settings::load()?)?.map(|(id, _)| id))
}

pub(crate) fn pick_with_settings(
    settings: &Settings,
) -> io::Result<Option<(ContextId, kube::config::Kubeconfig)>> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::other(
            "the context picker requires an interactive terminal",
        ));
    }

    let session = active_selection()?;
    let discovered;
    let sources = match &session {
        Some((_, _, sources)) => sources,
        None => {
            discovered = settings.discover()?;
            &discovered.sources
        }
    };
    let config = Sources::load(sources)?;
    let contexts = config.contexts();
    let picker = Picker::new(
        settings.theme,
        &contexts,
        &config,
        session.as_ref().map(|(id, _, _)| id),
    );
    with_terminal(|terminal| choose(terminal, &picker, &settings.groups))?
        .map(|id| config.select(&id).map(|config| (id, config)))
        .transpose()
}

fn with_terminal<T>(run: impl FnOnce(&mut DefaultTerminal) -> io::Result<T>) -> io::Result<T> {
    let selection = ratatui::try_init().and_then(|mut terminal| run(&mut terminal));
    let restored = ratatui::try_restore();
    selection.and_then(|selected| restored.map(|()| selected))
}

pub(crate) fn confirm_switch(theme: &Palette, name: &str) -> io::Result<bool> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "protected context requires confirmation in an interactive terminal",
        ));
    }

    with_terminal(|terminal| {
        loop {
            terminal.draw(|frame| draw_confirmation(theme, frame, name))?;
            match event::read()? {
                Event::Resize(_, _) => terminal.autoresize()?,
                Event::Key(key) => {
                    if let Some(confirmed) = confirmation_key(key) {
                        return Ok(confirmed);
                    }
                }
                _ => {}
            }
        }
    })
}

fn confirmation_key(key: KeyEvent) -> Option<bool> {
    if key.kind != KeyEventKind::Press {
        return None;
    }
    if matches!(key.code, KeyCode::Char('c' | 'C')) && key.modifiers.contains(KeyModifiers::CONTROL)
    {
        return Some(false);
    }
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('y' | 'Y') => Some(true),
        KeyCode::Char('n' | 'N') | KeyCode::Esc => Some(false),
        _ => None,
    }
}

fn draw_confirmation(theme: &Palette, frame: &mut Frame<'_>, name: &str) {
    let screen = frame.area();
    frame
        .buffer_mut()
        .set_style(screen, Style::default().add_modifier(Modifier::DIM));
    let name = name.escape_debug().to_string();
    let actions = Line::from(vec![
        Span::styled("y", Style::default().fg(theme.accent)),
        Span::raw(" Confirm   "),
        Span::styled("n / Esc", Style::default().fg(theme.accent)),
        Span::raw(" Cancel"),
    ]);
    let width = (Span::raw(&name).width() + 15)
        .max(actions.width() + 4)
        .min(72)
        .min(usize::from(screen.width)) as u16;
    let body_width = usize::from(width.saturating_sub(4)).max(1);
    let lines = (Span::raw(&name).width() + 11).div_ceil(body_width).min(3) as u16;
    let height = screen.height.min(lines + 5);
    let area = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .title(" Confirm switch ")
        .title_style(
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD),
        )
        .border_style(Style::default().fg(theme.warning))
        .style(Style::default().fg(theme.text).bg(theme.background));
    let inner = block.inner(area);
    let inner = inner.inner(Margin::new(u16::from(inner.width >= 4), 0));
    frame.render_widget(block, area);
    let [message, actions_area] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(u16::from(inner.height >= 2)),
    ])
    .areas(inner);
    let inset = u16::from(message.height > lines);
    let message = Rect {
        y: message.y + inset,
        height: message.height.saturating_sub(inset).min(lines),
        ..message
    };
    let name_style = Style::default()
        .fg(theme.warning)
        .add_modifier(Modifier::BOLD);
    let prompt = if message.width >= 12 {
        Line::from(vec![
            Span::raw("Switch to "),
            Span::styled(name, name_style),
            Span::raw("?"),
        ])
    } else {
        Line::styled(fit_text(&name, message.width), name_style)
    };
    frame.render_widget(Paragraph::new(prompt).wrap(Wrap { trim: false }), message);
    if actions.width() <= usize::from(actions_area.width) {
        frame.render_widget(actions, actions_area);
    } else {
        frame.render_widget(
            Line::styled("y / n / Esc", Style::default().fg(theme.accent)),
            actions_area,
        );
    }
}

fn choose(
    terminal: &mut DefaultTerminal,
    picker: &Picker<'_>,
    rules: &[Group],
) -> io::Result<Option<ContextId>> {
    let mut query = String::new();
    let groups = context_groups(rules, picker.contexts);
    let mut collapsed = HashSet::new();
    let mut details = false;
    let mut pending: Option<&ContextId> = None;
    let mut matcher = Matcher::new(Config::DEFAULT);
    let mut results = Results::new(picker.contexts, &groups, &collapsed, &query, &mut matcher);
    let mut list = ListState::default().with_selected(
        picker
            .active
            .and_then(|id| {
                results
                    .rows
                    .iter()
                    .position(|row| row.context().is_some_and(|context| &context.id == id))
            })
            .or_else(|| results.selection(None, false)),
    );
    let mut certificate_cache = HashMap::new();
    let mut checked_minute = None;

    loop {
        let selected = list
            .selected()
            .and_then(|index| results.rows.get(index))
            .copied();
        let mut certificates = [Status::NotConfigured; 3];
        if details && let Some(context) = selected.and_then(Row::context) {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |time| time.as_secs() as i64);
            let minute = now.div_euclid(60);
            if checked_minute != Some(minute) {
                certificate_cache.clear();
                checked_minute = Some(minute);
            }
            certificates = *certificate_cache.entry(&context.id).or_insert_with(|| {
                picker
                    .config
                    .resolve(&context.id)
                    .map_or([Status::Unknown; 3], |resolved| {
                        resolved.certificates(&context.id.source, now)
                    })
            });
        }
        let mut page_size = 1;
        terminal.draw(|frame| {
            page_size = usize::from(
                draw(
                    frame,
                    picker,
                    &results,
                    &mut list,
                    &mut matcher,
                    View {
                        query: &query,
                        details,
                        confirmation: pending.map(|id| id.name.as_str()),
                        certificates,
                    },
                )
                .max(1),
            );
        })?;

        let key = match event::read()? {
            Event::Resize(_, _) => {
                terminal.autoresize()?;
                continue;
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => key,
            _ => continue,
        };
        if matches!(key.code, KeyCode::Char('c' | 'C'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Ok(None);
        }
        if let Some(id) = pending {
            match confirmation_key(key) {
                Some(true) => return Ok(Some(id.clone())),
                Some(false) => pending = None,
                None => {}
            }
            continue;
        }

        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        let index = list.selected().unwrap_or_default();
        let last = results.rows.len().saturating_sub(1);
        let mut previous = selected;
        match key.code {
            KeyCode::Esc if query.is_empty() => return Ok(None),
            KeyCode::Esc => query.clear(),
            KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                query.clear()
            }
            KeyCode::Backspace => {
                query.pop();
            }
            KeyCode::Char(' ') | KeyCode::Enter
                if query.is_empty()
                    && plain
                    && (key.code == KeyCode::Char(' ')
                        || matches!(selected, Some(Row::Group { .. }))) =>
            {
                let Some(group) = selected.and_then(Row::group) else {
                    continue;
                };
                if !collapsed.remove(&group) {
                    collapsed.insert(group);
                }
                previous = results
                    .rows
                    .iter()
                    .copied()
                    .find(|row| matches!(row, Row::Group { index, .. } if *index == group));
            }
            KeyCode::Char(character) if plain && !character.is_control() => query.push(character),
            KeyCode::Enter => {
                if let Some(context) = selected.and_then(Row::context) {
                    if protected_group(rules, &context.id.name).is_some() {
                        pending = Some(&context.id);
                    } else {
                        return Ok(Some(context.id.clone()));
                    }
                }
                continue;
            }
            KeyCode::Tab => {
                details = !details;
                continue;
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                let next = match key.code {
                    KeyCode::Up => index.saturating_sub(1),
                    KeyCode::Down => index.saturating_add(1),
                    KeyCode::PageUp => index.saturating_sub(page_size),
                    _ => index.saturating_add(page_size),
                }
                .min(last);
                list.select((!results.rows.is_empty()).then_some(next));
                continue;
            }
            _ => continue,
        }
        results = Results::new(picker.contexts, &groups, &collapsed, &query, &mut matcher);
        list.select(results.selection(previous, !query.is_empty()));
    }
}

struct View<'a> {
    query: &'a str,
    details: bool,
    confirmation: Option<&'a str>,
    certificates: [Status; 3],
}

fn draw(
    frame: &mut Frame<'_>,
    picker: &Picker<'_>,
    results: &Results<'_>,
    list: &mut ListState,
    matcher: &mut Matcher,
    view: View<'_>,
) -> u16 {
    let theme = picker.theme;
    let screen = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().fg(theme.text).bg(theme.background)),
        screen,
    );
    let area = screen.inner(Margin::new(
        u16::from(screen.width >= 16),
        u16::from(screen.height >= 12),
    ));
    let header_height = u16::from(area.height >= 5);
    let [header, _, search, rule, content, footer_rule, keys] = Layout::vertical([
        Constraint::Length(header_height),
        Constraint::Length(header_height),
        Constraint::Length(1),
        Constraint::Length(u16::from(area.height >= 6)),
        Constraint::Fill(1),
        Constraint::Length(u16::from(area.height >= 8)),
        Constraint::Length(u16::from(area.height >= 4)),
    ])
    .areas(area);

    let title = Line::from(vec![
        Span::styled(
            "kshift",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            concat!(" v", env!("CARGO_PKG_VERSION")),
            Style::default().fg(theme.muted),
        ),
    ]);
    let [title_area, status] = Layout::horizontal([
        Constraint::Length(title.width() as u16 + 1),
        Constraint::Fill(1),
    ])
    .areas(header);
    frame.render_widget(title, title_area);
    let (active, color) = picker.active.map_or_else(
        || ("None".to_owned(), theme.muted),
        |id| (id.name.escape_debug().to_string(), theme.success),
    );
    let label = "Current: ";
    let min_value_width = if picker.active.is_some() { 1 } else { 4 };
    let label = if usize::from(status.width) >= label.len() + min_value_width {
        label
    } else {
        ""
    };
    let active = fit_text(&active, status.width.saturating_sub(label.len() as u16));
    frame.render_widget(
        Line::from(vec![
            Span::styled(label, Style::default().fg(theme.muted)),
            Span::styled(active, Style::default().fg(color)),
        ])
        .right_aligned(),
        status,
    );
    draw_search(
        theme,
        frame,
        search,
        view.query,
        format!("{}/{}", results.count, picker.contexts.len()),
        view.confirmation.is_none(),
    );
    draw_divider(theme, frame, rule);
    draw_divider(theme, frame, footer_rule);

    let selected = list
        .selected()
        .and_then(|index| results.rows.get(index))
        .copied();
    let names = if view.details {
        let [names, divider, details] = if content.width >= 44 {
            Layout::horizontal([
                Constraint::Fill(3),
                Constraint::Length(1),
                Constraint::Fill(2),
            ])
            .areas(content)
        } else {
            Layout::vertical([
                Constraint::Fill(2),
                Constraint::Length(u16::from(content.height >= 4)),
                Constraint::Fill(3),
            ])
            .areas(content)
        };
        if content.width >= 44 {
            frame.render_widget(
                Block::new()
                    .borders(Borders::LEFT)
                    .border_style(Style::default().fg(theme.border)),
                divider,
            );
        } else {
            draw_divider(theme, frame, divider);
        }
        draw_details(
            frame,
            picker,
            selected.and_then(Row::context),
            details.inner(Margin::new(u16::from(details.width >= 12), 0)),
            view.certificates,
        );
        names
    } else {
        content
    };
    let page_size = draw_contexts(frame, picker, results, list, matcher, names);

    draw_shortcuts(
        theme,
        frame,
        keys,
        !view.query.is_empty(),
        view.details,
        matches!(results.rows.first(), Some(Row::Group { .. })),
    );
    if let Some(name) = view.confirmation {
        draw_confirmation(theme, frame, name);
    }
    page_size
}

fn draw_shortcuts(
    theme: &Palette,
    frame: &mut Frame<'_>,
    area: Rect,
    searching: bool,
    details: bool,
    grouped: bool,
) {
    let mut keys = vec![("↑↓", " Navigate"), ("Enter", " Switch")];
    if grouped && !searching {
        keys.push(("Space", " Fold"));
    }
    keys.push(("Tab", if details { " Hide details" } else { " Details" }));
    keys.push(("Esc", if searching { " Clear" } else { " Quit" }));
    let line = |compact: bool| {
        let mut spans = Vec::new();
        for (index, &(key, label)) in keys.iter().enumerate() {
            if index != 0 {
                spans.push(Span::raw(if compact { "  " } else { "   " }));
            }
            spans.push(Span::styled(key, Style::default().fg(theme.accent)));
            if !compact || matches!(key, "Tab" | "Esc") {
                spans.push(Span::styled(label, Style::default().fg(theme.muted)));
            }
        }
        Line::from(spans)
    };
    let full = line(false);
    let compact = line(true);
    let hints = if full.width() <= usize::from(area.width) {
        full
    } else if compact.width() <= usize::from(area.width) {
        compact
    } else {
        let (key, label) = keys[keys.len() - 1];
        Line::from(vec![
            Span::styled(key, Style::default().fg(theme.accent)),
            Span::styled(label, Style::default().fg(theme.muted)),
        ])
    };
    frame.render_widget(hints, area);
}

fn draw_search(
    theme: &Palette,
    frame: &mut Frame<'_>,
    area: Rect,
    query: &str,
    count: String,
    cursor: bool,
) {
    let [prefix, input, total] = Layout::horizontal([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length((count.len() as u16 + 1).min(area.width.saturating_sub(4))),
    ])
    .areas(area);
    frame.render_widget(
        Line::styled("❯ ", Style::default().fg(theme.accent)),
        prefix,
    );
    frame.render_widget(
        Line::styled(count, Style::default().fg(theme.muted)).right_aligned(),
        total,
    );
    let text = Span::raw(query.escape_debug().to_string());
    let width = text.width();
    let visible = input.width.saturating_sub(1);
    let offset = width.saturating_sub(usize::from(visible));
    frame.render_widget(
        Paragraph::new(Line::from(text)).scroll((0, offset.min(usize::from(u16::MAX)) as u16)),
        input,
    );
    if cursor && !input.is_empty() {
        frame.set_cursor_position((input.x + width.min(usize::from(visible)) as u16, input.y));
    }
}

fn draw_contexts(
    frame: &mut Frame<'_>,
    picker: &Picker<'_>,
    results: &Results<'_>,
    list: &mut ListState,
    matcher: &mut Matcher,
    area: Rect,
) -> u16 {
    let theme = picker.theme;
    if results.rows.is_empty() {
        frame.render_widget(
            Line::styled("No matching contexts", Style::default().fg(theme.muted)),
            area,
        );
        *list.offset_mut() = 0;
        return area.height;
    }

    let height = usize::from(area.height);
    let len = results.visual_rows.len();
    let selected = list
        .selected()
        .and_then(|index| results.positions.get(index).copied());
    let mut offset = list.offset().min(len.saturating_sub(height));
    if !area.is_empty()
        && let Some(selected) = selected
    {
        offset = offset.clamp((selected + 1).saturating_sub(height), selected);
    }
    *list.offset_mut() = offset;
    let visible = &results.visual_rows[offset..(offset + height).min(len)];
    if area.is_empty() {
        return visible.iter().flatten().count() as u16;
    }
    let mut buffer = Vec::new();
    let mut indices = Vec::new();
    let mut highlight = |name: &str, regular, matched| {
        indices.clear();
        let found = results.pattern.as_ref().and_then(|pattern| {
            let name = Utf32Str::new(name, &mut buffer);
            pattern.indices(name, matcher, &mut indices)?;
            Some(name.is_ascii())
        });
        if let Some(byte_offsets) = found {
            indices.sort_unstable();
            indices.dedup();
            highlighted_name(name, &indices, byte_offsets, regular, matched)
        } else {
            highlighted_name(name, &[], false, regular, matched)
        }
    };
    let mut items = Vec::with_capacity(visible.len());
    for &index in visible {
        let Some(index) = index else {
            items.push(ListItem::new(""));
            continue;
        };
        let entry = &results.rows[index];
        let selected = list.selected() == Some(index);
        let spans = match entry {
            Row::Group {
                name,
                automatic,
                expanded,
                count,
                ..
            } => {
                let style = Style::default()
                    .fg(theme.group_color(name, *automatic))
                    .add_modifier(Modifier::BOLD);
                let mut spans = vec![Span::styled(if *expanded { "▾ " } else { "▸ " }, style)];
                spans.extend(highlight(
                    name,
                    style,
                    style.fg(theme.accent).add_modifier(Modifier::UNDERLINED),
                ));
                if !expanded {
                    spans.push(Span::styled(
                        format!(" ({count})"),
                        Style::default().fg(theme.muted),
                    ));
                }
                spans
            }
            Row::Context(context, group) => {
                let active = picker.active == Some(&context.id);
                let style = if active {
                    Style::default()
                        .fg(theme.success)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.text)
                };
                let marker = match (selected, active) {
                    (true, _) => "› ",
                    (false, true) => "✓ ",
                    _ => "  ",
                };
                let mut spans = vec![
                    Span::raw(if group.is_some() { "  " } else { "" }),
                    Span::styled(marker, style),
                ];
                let name = &context.id.name;
                spans.extend(highlight(name, style, style.fg(theme.accent)));
                if picker.duplicates.contains(name.as_str()) {
                    let source = context
                        .id
                        .source
                        .file_name()
                        .unwrap_or(context.id.source.as_os_str());
                    spans.push(Span::styled(
                        format!(" · {}", source.to_string_lossy().escape_debug()),
                        Style::default().fg(theme.muted),
                    ));
                }
                spans
            }
        };
        items.push(ListItem::new(Line::from(spans)));
    }
    let mut visual = ListState::default().with_selected(
        selected
            .and_then(|index| index.checked_sub(offset))
            .filter(|&index| index < visible.len()),
    );
    frame.render_stateful_widget(
        List::new(items).highlight_style(Style::default().bg(theme.surface)),
        area,
        &mut visual,
    );
    visible.iter().flatten().count() as u16
}

fn highlighted_name(
    name: &str,
    indices: &[u32],
    byte_offsets: bool,
    regular: Style,
    matched: Style,
) -> Vec<Span<'static>> {
    if indices.is_empty() {
        return vec![Span::styled(name.escape_debug().to_string(), regular)];
    }
    let text = Span::raw(name);
    let mut spans = Vec::new();
    let mut run_start = 0;
    let mut run_style = regular;
    let mut end = 0;
    let mut index = 0;
    let mut matches = indices.iter().copied().peekable();
    let mut set_style = |start, style| {
        if style != run_style {
            if run_start < start {
                spans.push(Span::styled(
                    name[run_start..start].escape_debug().to_string(),
                    run_style,
                ));
            }
            run_start = start;
            run_style = style;
        }
    };
    for grapheme in text.styled_graphemes(regular) {
        let symbol = grapheme.symbol;
        let start = symbol.as_ptr() as usize - name.as_ptr() as usize;
        if end < start {
            // Ratatui omits control characters from the grapheme iterator.
            index += nucleo_matcher::chars::graphemes(&name[end..start]).count();
            set_style(end, regular);
        }
        end = start + symbol.len();
        let range = if byte_offsets {
            start..end
        } else {
            index..index + 1
        };
        while matches.next_if(|i| (*i as usize) < range.start).is_some() {}
        let style = if matches.next_if(|i| (*i as usize) < range.end).is_some() {
            matched
        } else {
            regular
        };
        index += 1;
        set_style(start, style);
    }
    if end < name.len() {
        set_style(end, regular);
    }
    spans.push(Span::styled(
        name[run_start..].escape_debug().to_string(),
        run_style,
    ));
    spans
}

fn draw_divider(theme: &Palette, frame: &mut Frame<'_>, area: Rect) {
    frame.render_widget(
        Block::new()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(theme.border)),
        area,
    );
}

fn draw_details(
    frame: &mut Frame<'_>,
    picker: &Picker<'_>,
    selected: Option<&ContextSummary>,
    area: Rect,
    certificates: [Status; 3],
) {
    let theme = picker.theme;
    if area.is_empty() {
        return;
    }
    let Some(context) = selected else {
        frame.render_widget(
            Line::styled("No context selected", Style::default().fg(theme.muted)),
            area,
        );
        return;
    };
    let [title, body] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    let name = context.id.name.escape_debug().to_string();
    let active = picker.active == Some(&context.id);
    frame.render_widget(
        Line::styled(
            fit_text(&name, title.width),
            Style::default()
                .fg(if active { theme.success } else { theme.text })
                .add_modifier(Modifier::BOLD),
        ),
        title,
    );

    let resolved = match picker.config.resolve(&context.id) {
        Ok(resolved) => resolved,
        Err(error) => {
            frame.render_widget(
                Paragraph::new(error.to_string())
                    .wrap(Wrap { trim: false })
                    .style(Style::default().fg(theme.error)),
                body,
            );
            return;
        }
    };
    let definition = resolved.context.context.as_ref().unwrap();
    let (server, server_color) = resolved
        .cluster
        .cluster
        .as_ref()
        .and_then(|cluster| cluster.server.as_deref())
        .and_then(display_server)
        .map_or_else(
            || ("Unavailable".into(), theme.warning),
            |server| (server, theme.text),
        );
    let auth = resolved
        .user
        .and_then(|entry| entry.auth_info.as_ref())
        .map_or("Not configured", authentication);

    let fields = [
        (Some("CONTEXT"), "Cluster"),
        (None, "API Server"),
        (None, "Namespace"),
        (None, "Source"),
        (Some("AUTHENTICATION"), "User"),
        (None, "Authentication"),
        (Some("CERTIFICATES"), "Cluster CA"),
        (None, "OIDC CA"),
        (None, "Client certificate"),
    ];
    let label_width = fields
        .iter()
        .map(|&(_, label)| Span::raw(label).width() as u16)
        .max()
        .unwrap_or_default();
    let value_offset = label_width + 2;
    let column_width = body.width.saturating_sub(value_offset);
    // Keep the common status label readable on one line in the value column.
    let stacked = usize::from(column_width) < Span::raw("Not configured").width();
    let (value_x, value_width) = if stacked {
        (body.x, body.width)
    } else {
        (body.x + value_offset, column_width)
    };
    let home = std::env::var_os("HOME");
    let source = display_path(
        &context.id.source,
        home.as_deref().map(std::path::Path::new),
    );
    let values = [
        Line::styled(
            resolved.cluster.name.escape_debug().to_string(),
            Style::default().fg(theme.text),
        ),
        Line::styled(server, Style::default().fg(server_color)),
        Line::styled(
            definition
                .namespace
                .as_deref()
                .filter(|name| !name.is_empty())
                .unwrap_or("default")
                .escape_debug()
                .to_string(),
            Style::default().fg(theme.text),
        ),
        Line::styled(source, Style::default().fg(theme.sky)),
        resolved.user.map_or_else(
            || Line::styled("Not configured", Style::default().fg(theme.muted)),
            |user| {
                Line::styled(
                    user.name.escape_debug().to_string(),
                    Style::default().fg(theme.text),
                )
            },
        ),
        Line::styled(
            auth,
            Style::default().fg(if auth == "Not configured" {
                theme.muted
            } else {
                theme.text
            }),
        ),
        certificate_line(theme, certificates[0], value_width),
        certificate_line(theme, certificates[1], value_width),
        certificate_line(theme, certificates[2], value_width),
    ]
    .map(|line| {
        let paragraph = Paragraph::new(line).wrap(Wrap { trim: true });
        let lines = paragraph.line_count(value_width).max(1);
        (paragraph, lines)
    });

    let sections = fields
        .iter()
        .filter(|(section, _)| section.is_some())
        .count();
    let height = usize::from(body.height);
    let label_rows = fields.len() * usize::from(stacked);
    let natural_rows = label_rows + values.iter().map(|(_, rows)| rows).sum::<usize>();
    let headings = height >= natural_rows + sections;
    let spacing = height >= natural_rows + 2 * sections;
    // Leave room for at least one line per field when the panel is short.
    let mut extra = height.saturating_sub(
        label_rows + fields.len() + sections * (usize::from(headings) + usize::from(spacing)),
    );
    let mut y = body.y;
    for ((section, label), (value, rows)) in fields.into_iter().zip(values) {
        if let Some(section) = section.filter(|_| headings) {
            y += u16::from(spacing);
            frame.render_widget(
                Line::styled(
                    section,
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Rect::new(body.x, y, body.width, 1),
            );
            y += 1;
        }
        if y >= body.bottom() {
            break;
        }
        frame.render_widget(
            Line::styled(
                label,
                Style::default()
                    .fg(theme.detail_label)
                    .add_modifier(Modifier::BOLD),
            ),
            Rect::new(body.x, y, if stacked { body.width } else { label_width }, 1),
        );
        y += u16::from(stacked);
        let rows = rows.min(extra + 1).min(usize::from(body.bottom() - y));
        frame.render_widget(value, Rect::new(value_x, y, value_width, rows as u16));
        y += rows as u16;
        extra -= rows.saturating_sub(1);
    }
}

fn display_path(path: &std::path::Path, home: Option<&std::path::Path>) -> String {
    let relative = home
        .filter(|home| home.is_absolute())
        .and_then(|home| path.strip_prefix(home).ok());
    match relative {
        Some(path) if path.as_os_str().is_empty() => "~".into(),
        Some(path) => format!("~/{}", path.to_string_lossy().escape_debug()),
        None => path.to_string_lossy().escape_debug().to_string(),
    }
}

fn fit_text(text: &str, width: u16) -> String {
    if Span::raw(text).width() <= usize::from(width) {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut available = usize::from(width - 1);
    let mut kept = String::new();
    for character in text.chars() {
        let size = Span::raw(character.encode_utf8(&mut [0; 4]) as &str).width();
        if size > available {
            break;
        }
        available -= size;
        kept.push(character);
    }
    format!("{kept}…")
}

fn certificate_line(theme: &Palette, status: Status, width: u16) -> Line<'static> {
    let compact = width < 27;
    let (label, color) = match status {
        Status::Valid(seconds) => (
            format!("✓ Valid · {} left", duration_label(seconds, compact)),
            theme.success,
        ),
        Status::ExpiresSoon(seconds) => (
            format!("! Expires in {}", duration_label(seconds, compact)),
            theme.warning,
        ),
        Status::Expired(0..=59) => ("✕ Expired · just now".into(), theme.error),
        Status::Expired(seconds) => (
            format!("✕ Expired · {} ago", duration_label(seconds, compact)),
            theme.error,
        ),
        Status::NotConfigured => ("Not configured".into(), theme.muted),
        Status::NotYetValid => ("Not yet valid".into(), theme.muted),
        Status::Unknown | Status::UnsupportedExec => ("Unknown".into(), theme.muted),
    };
    let label = if Span::raw(&label).width() > usize::from(width) {
        match status {
            Status::Valid(seconds) => format!("✓ {} left", duration_label(seconds, true)),
            Status::ExpiresSoon(seconds) => format!("! {} left", duration_label(seconds, true)),
            Status::Expired(0..=59) => "✕ Expired".into(),
            Status::Expired(seconds) => format!("✕ {} ago", duration_label(seconds, true)),
            Status::NotConfigured => "N/A".into(),
            _ => label,
        }
    } else {
        label
    };
    Line::styled(label, Style::default().fg(color))
}

fn duration_label(seconds: u64, compact: bool) -> String {
    let (value, unit, short) = match seconds {
        SECONDS_PER_DAY.. => (seconds / SECONDS_PER_DAY, "day", "d"),
        3_600.. => (seconds / 3_600, "hour", "h"),
        60.. => (seconds / 60, "minute", "m"),
        _ => return if compact { "<1m" } else { "<1 minute" }.into(),
    };
    if compact {
        format!("{value}{short}")
    } else {
        let plural = if value == 1 { "" } else { "s" };
        format!("{value} {unit}{plural}")
    }
}

fn display_server(server: &str) -> Option<String> {
    let (scheme, address) = server.split_once("://")?;
    let authority = address.split(['/', '?', '#']).next()?;
    let host = authority
        .rsplit('@')
        .next()
        .filter(|host| !host.is_empty())?;
    Some(format!(
        "{}://{}",
        scheme.escape_debug(),
        host.escape_debug()
    ))
}

fn authentication(user: &kube::config::AuthInfo) -> &'static str {
    if user.exec.is_some() {
        "Exec plugin"
    } else if let Some(provider) = &user.auth_provider {
        if provider.name == "oidc" {
            "OIDC"
        } else {
            "Auth provider"
        }
    } else if user.client_certificate.is_some() || user.client_certificate_data.is_some() {
        "Client certificate"
    } else if user.token.is_some()
        || user
            .token_file
            .as_ref()
            .is_some_and(|path| !path.is_empty())
    {
        "Bearer token"
    } else if user.username.is_some() || user.password.is_some() {
        "Basic auth"
    } else {
        "Not configured"
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::{Backend, TestBackend};
    use ratatui::buffer::Buffer;

    use super::*;
    use crate::theme::{MOCHA, Theme};

    fn fixture_sources() -> Sources {
        let sources =
            std::env::join_paths(["tests/fixtures/a.yaml", "tests/fixtures/b.yaml"]).unwrap();
        Sources::load(&sources).unwrap()
    }

    fn test_terminal(width: u16, height: u16) -> Terminal<TestBackend> {
        Terminal::new(TestBackend::new(width, height)).unwrap()
    }

    fn lines(buffer: &Buffer) -> Vec<String> {
        buffer
            .content()
            .chunks(usize::from(buffer.area.width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    #[test]
    fn empty_search_shows_only_the_prompt_and_positions_the_cursor() {
        let mut terminal = test_terminal(24, 1);
        let frame = terminal
            .draw(|frame| draw_search(&MOCHA, frame, frame.area(), "", "3/3".into(), true))
            .unwrap();
        assert_eq!(lines(frame.buffer), ["❯                    3/3"]);
        let cursor = terminal.backend_mut().get_cursor_position().unwrap();
        assert_eq!((cursor.x, cursor.y), (2, 0));
    }

    #[test]
    fn picker_aligns_shared_markers_and_highlights_the_active_source() {
        let config = fixture_sources();
        let contexts = config.contexts();
        let picker = Picker::new(&MOCHA, &contexts, &config, Some(&contexts[1].id));
        let mut matcher = Matcher::new(Config::DEFAULT);
        let results = Results::new(&contexts, &[], &HashSet::new(), "DV", &mut matcher);
        let mut terminal = test_terminal(80, 20);
        for selected in [0, 1] {
            let frame = terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &picker,
                        &results,
                        &mut ListState::default().with_selected(Some(selected)),
                        &mut Matcher::new(Config::DEFAULT),
                        View {
                            query: "DV",
                            details: false,
                            confirmation: None,
                            certificates: [Status::Unknown; 3],
                        },
                    );
                })
                .unwrap();
            let rows = lines(frame.buffer);
            for (index, source) in ["a.yaml", "b.yaml"].iter().enumerate() {
                let (y, row) = rows
                    .iter()
                    .enumerate()
                    .find(|(_, line)| line.contains(source))
                    .unwrap();
                let cell = |x| frame.buffer.cell((x, y as u16)).unwrap();
                assert_eq!(row.chars().position(|ch| ch == 'd'), Some(3));
                assert_eq!(
                    cell(1).symbol(),
                    if selected == index {
                        "›"
                    } else if index == 1 {
                        "✓"
                    } else {
                        " "
                    }
                );
                let color = if index == 1 {
                    MOCHA.success
                } else {
                    MOCHA.text
                };
                assert_eq!(cell(1).fg, color);
                assert_eq!(cell(3).fg, MOCHA.accent);
                assert_eq!(cell(4).fg, color);
                assert_eq!(cell(5).fg, MOCHA.accent);
                assert_eq!(cell(5).modifier.contains(Modifier::BOLD), index == 1);
                assert_eq!(
                    cell(78).bg,
                    if selected == index {
                        MOCHA.surface
                    } else {
                        MOCHA.background
                    }
                );
            }
        }
    }

    #[test]
    fn fuzzy_search_matches_skipped_letters_and_ranks_duplicate_names_stably() {
        let config = fixture_sources();
        let mut contexts = config.contexts();
        let mut matcher = Matcher::new(Config::DEFAULT);
        let collapsed = HashSet::new();
        let matches = Results::new(&contexts, &[], &collapsed, "STG", &mut matcher);
        assert_eq!(matches.count, 1);
        let context = matches.rows[0].context().unwrap();
        assert_eq!(context.id.name, "staging");
        assert_eq!(
            Results::new(&contexts, &[], &collapsed, "zzz", &mut matcher).count,
            0
        );

        let mut lower_ranked = contexts.pop().unwrap();
        lower_ranked.id.name = "de-v".into();
        contexts.insert(0, lower_ranked);
        let matches = Results::new(&contexts, &[], &collapsed, "DEV", &mut matcher);
        assert_eq!(
            matches
                .rows
                .iter()
                .filter_map(|row| row.context())
                .map(|context| &context.id)
                .collect::<Vec<_>>(),
            [&contexts[1].id, &contexts[2].id, &contexts[0].id],
        );

        contexts[0].id.name = "監e\u{301}-視".into();
        let matches = Results::new(&contexts, &[], &collapsed, "監視", &mut matcher);
        let name = &contexts[0].id.name;
        let mut buffer = Vec::new();
        let mut indices = Vec::new();
        let text = Utf32Str::new(name, &mut buffer);
        assert!(
            matches
                .pattern
                .as_ref()
                .unwrap()
                .indices(text, &mut matcher, &mut indices)
                .is_some()
        );
        let spans = highlighted_name(
            name,
            &indices,
            text.is_ascii(),
            Style::default(),
            Style::default().fg(MOCHA.accent),
        );
        assert_eq!(
            spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            r"監e\u{301}-視"
        );
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.style.fg == Some(MOCHA.accent))
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            "監視"
        );

        contexts[0].id.name = "e\u{301}-dev".into();
        let matches = Results::new(&contexts, &[], &collapsed, "e-", &mut matcher);
        let name = &contexts[0].id.name;
        let mut buffer = Vec::new();
        let mut indices = Vec::new();
        let text = Utf32Str::new(name, &mut buffer);
        assert!(
            matches
                .pattern
                .as_ref()
                .unwrap()
                .indices(text, &mut matcher, &mut indices)
                .is_some()
        );
        let spans = highlighted_name(
            name,
            &indices,
            text.is_ascii(),
            Style::default(),
            Style::default().fg(MOCHA.accent),
        );
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.style.fg == Some(MOCHA.accent))
                .map(|span| span.content.as_ref())
                .collect::<String>(),
            r"e\u{301}-"
        );
    }

    #[test]
    fn matching_group_names_include_members_without_duplicating_search_results() {
        let config = fixture_sources();
        let mut contexts = config.contexts();
        contexts[0].id.name = "de-v".into();
        let groups = [
            ContextGroup {
                name: "Backend",
                automatic: false,
                contexts: vec![&contexts[1], &contexts[2]],
            },
            ContextGroup {
                name: "DEV Platform",
                automatic: false,
                contexts: vec![&contexts[2], &contexts[0], &contexts[1]],
            },
            ContextGroup {
                name: "Platform Apps",
                automatic: false,
                contexts: vec![&contexts[0], &contexts[2]],
            },
        ];
        let ids = |results: &Results<'_>| {
            results
                .rows
                .iter()
                .filter_map(|row| {
                    row.context()
                        .map(|context| (row.group().unwrap(), context.id.clone()))
                })
                .collect::<Vec<_>>()
        };
        let collapsed = HashSet::from([1, 2]);
        let mut matcher = Matcher::new(Config::DEFAULT);
        assert_eq!(
            Results::new(&contexts, &groups, &collapsed, "PLTF staging", &mut matcher).count,
            0
        );
        let by_group = Results::new(&contexts, &groups, &collapsed, "PLTF", &mut matcher);
        assert_eq!(by_group.count, 3);
        assert_eq!(
            ids(&by_group),
            [
                (1, contexts[2].id.clone()),
                (1, contexts[0].id.clone()),
                (1, contexts[1].id.clone()),
                (2, contexts[0].id.clone()),
                (2, contexts[2].id.clone()),
            ]
        );
        assert!(by_group.rows.iter().all(|row| !matches!(
            row,
            Row::Group {
                expanded: false,
                ..
            }
        )));

        let overlap = Results::new(&contexts, &groups, &collapsed, "DEV", &mut matcher);
        assert_eq!(overlap.count, 3);
        assert_eq!(
            ids(&overlap),
            [
                (0, contexts[1].id.clone()),
                (1, contexts[1].id.clone()),
                (1, contexts[0].id.clone()),
                (1, contexts[2].id.clone()),
                (2, contexts[0].id.clone()),
            ]
        );

        let picker = Picker::new(&MOCHA, &contexts, &config, None);
        let mut terminal = test_terminal(80, 20);
        let frame = terminal
            .draw(|frame| {
                draw_contexts(
                    frame,
                    &picker,
                    &overlap,
                    &mut ListState::default(),
                    &mut matcher,
                    frame.area(),
                );
            })
            .unwrap();
        let rows = lines(frame.buffer);
        let group = rows
            .iter()
            .position(|row| row.starts_with("▾ DEV Platform"))
            .unwrap() as u16;
        let matched = frame.buffer.cell((2, group)).unwrap();
        assert_eq!(matched.fg, MOCHA.accent);
        assert!(matched.modifier.contains(Modifier::UNDERLINED));
        let unmatched = frame.buffer.cell((6, group)).unwrap();
        assert_eq!(unmatched.fg, MOCHA.group_color("DEV Platform", false));
        assert!(!unmatched.modifier.contains(Modifier::UNDERLINED));
        assert_eq!(frame.buffer.cell((4, group + 1)).unwrap().fg, MOCHA.accent);
        assert_eq!(frame.buffer.cell((4, group + 3)).unwrap().fg, MOCHA.text);

        let cleared = Results::new(&contexts, &groups, &collapsed, "", &mut matcher);
        assert!(matches!(
            cleared.rows[3..],
            [
                Row::Group {
                    index: 1,
                    expanded: false,
                    count: 3,
                    ..
                },
                Row::Group {
                    index: 2,
                    expanded: false,
                    count: 2,
                    ..
                },
            ]
        ));
    }

    #[test]
    fn scrolling_and_resizing_keep_group_separators_and_highlight_visible_matches() {
        let config = fixture_sources();
        let mut contexts = config.contexts();
        contexts[0].id.name = "監視".into();
        contexts[2].id.name = "監視".into();
        let picker = Picker::new(&MOCHA, &contexts, &config, Some(&contexts[2].id));
        let groups = [
            ContextGroup {
                name: "First",
                automatic: false,
                contexts: vec![&contexts[0]],
            },
            ContextGroup {
                name: "Second",
                automatic: false,
                contexts: vec![&contexts[2]],
            },
        ];
        let mut matcher = Matcher::new(Config::DEFAULT);
        let results = Results::new(&contexts, &groups, &HashSet::new(), "監", &mut matcher);
        let mut list = ListState::default().with_selected(Some(1));
        let mut terminal = test_terminal(40, 2);
        let mut draw_list = |list: &mut ListState, height| {
            terminal.backend_mut().resize(40, height);
            terminal.autoresize().unwrap();
            let mut page_size = 0;
            let frame = terminal
                .draw(|frame| {
                    page_size =
                        draw_contexts(frame, &picker, &results, list, &mut matcher, frame.area());
                })
                .unwrap();
            (page_size, frame.buffer.clone())
        };

        let (page_size, first) = draw_list(&mut list, 2);
        assert_eq!((list.offset(), page_size), (0, 2));
        assert!(!lines(&first).iter().any(|row| row.contains("b.yaml")));

        list.select(Some(list.selected().unwrap() + usize::from(page_size)));
        let (page_size, second) = draw_list(&mut list, 2);
        assert_eq!((list.offset(), page_size), (3, 2));
        let rows = lines(&second);
        assert!(rows[1].contains("› 監") && rows[1].contains(" · b.yaml"));
        let matched = second.cell((4, 1)).unwrap();
        assert_eq!((matched.fg, matched.bg), (MOCHA.accent, MOCHA.surface));

        let (page_size, resized) = draw_list(&mut list, 4);
        assert_eq!((list.offset(), page_size), (1, 3));
        assert!(lines(&resized)[1].trim().is_empty());

        list.select(Some(list.selected().unwrap() - usize::from(page_size)));
        let (page_size, first) = draw_list(&mut list, 2);
        assert_eq!((list.offset(), page_size), (0, 2));
        assert!(lines(&first)[0].contains("First"));
    }

    #[test]
    fn grouped_search_preserves_selected_identity_and_restores_collapsed_groups() {
        let config = fixture_sources();
        let contexts = config.contexts();
        let groups = [
            ContextGroup {
                name: "all",
                automatic: false,
                contexts: contexts.iter().collect(),
            },
            ContextGroup {
                name: "also dev",
                automatic: false,
                contexts: vec![&contexts[1]],
            },
        ];
        let collapsed = HashSet::from([0, 1]);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let found = Results::new(&contexts, &groups, &collapsed, "DEV", &mut matcher);
        assert_eq!(found.count, 2);
        assert_eq!(
            found
                .rows
                .iter()
                .filter_map(|row| row.context())
                .map(|context| &context.id)
                .collect::<Vec<_>>(),
            [&contexts[0].id, &contexts[1].id, &contexts[1].id]
        );
        let previous = found.rows.last().copied();
        let narrower = Results::new(&contexts, &groups, &collapsed, "DEV E", &mut matcher);
        assert_eq!(narrower.selection(previous, true), Some(4));
        let cleared = Results::new(&contexts, &groups, &collapsed, "", &mut matcher);
        assert_eq!(cleared.count, 3);
        assert_eq!(cleared.selection(previous, false), Some(1));
        assert!(cleared.rows.iter().all(|row| matches!(
            row,
            Row::Group {
                expanded: false,
                ..
            }
        )));
        let empty = Results::new(&contexts, &groups, &collapsed, "zzz", &mut matcher);
        assert_eq!(empty.selection(previous, true), None);
    }

    #[test]
    fn picker_has_one_search_row_and_optional_details_across_sizes_and_themes() {
        let config = fixture_sources();
        let contexts = config.contexts();
        let mut matcher = Matcher::new(Config::DEFAULT);
        let results = Results::new(&contexts, &[], &HashSet::new(), "stg", &mut matcher);
        let mut list = ListState::default().with_selected(Some(0));
        for theme in [Theme::CatppuccinMocha, Theme::TokyoNight, Theme::Dracula] {
            let picker = Picker::new(theme.palette(), &contexts, &config, Some(&contexts[0].id));
            let mut terminal = test_terminal(100, 24);
            for (width, height, details) in [
                (100, 24, false),
                (100, 24, true),
                (43, 24, true),
                (15, 8, true),
                (4, 2, true),
                (1, 1, true),
                (100, 24, false),
            ] {
                terminal.backend_mut().resize(width, height);
                terminal.autoresize().unwrap();
                let frame = terminal
                    .draw(|frame| {
                        draw(
                            frame,
                            &picker,
                            &results,
                            &mut list,
                            &mut Matcher::new(Config::DEFAULT),
                            View {
                                query: "stg",
                                details,
                                confirmation: None,
                                certificates: [Status::Unknown; 3],
                            },
                        );
                    })
                    .unwrap();
                assert_eq!(list.selected(), Some(0));
                if width == 100 {
                    let rows = lines(frame.buffer);
                    assert!(
                        rows[1]
                            .trim_start()
                            .starts_with(concat!("kshift v", env!("CARGO_PKG_VERSION")))
                    );
                    assert!(rows[1].trim_end().ends_with("Current: dev"));
                    let label = frame.buffer.cell((87, 1)).unwrap();
                    assert_eq!((label.symbol(), label.fg), ("C", picker.theme.muted));
                    let active = frame.buffer.cell((96, 1)).unwrap();
                    assert_eq!((active.symbol(), active.fg), ("d", picker.theme.success));
                    let name = frame.buffer.cell((1, 1)).unwrap();
                    assert_eq!(name.fg, picker.theme.accent);
                    assert!(name.modifier.contains(Modifier::BOLD));
                    let version = frame.buffer.cell((8, 1)).unwrap();
                    assert_eq!(version.fg, picker.theme.muted);
                    assert!(!version.modifier.contains(Modifier::BOLD));
                    assert!(rows[2].trim().is_empty());
                    assert!(rows[3].contains("❯ stg") && rows[3].contains("1/3"));
                    assert!(rows[4].contains('─'));
                    assert!(rows[5].contains("› staging"));
                    assert!(!rows[21..].iter().any(|row| row.contains("Current:")));
                    assert!(rows[22].contains("Esc Clear"));
                    assert_eq!(rows.iter().any(|row| row.contains("API Server")), details);
                    assert_eq!(rows[22].contains("Tab Hide details"), details);
                    assert_eq!(terminal.backend_mut().get_cursor_position().unwrap().y, 3);
                }
            }
        }
    }

    #[test]
    fn header_fits_long_active_names_and_shows_none_outside_a_session() {
        let config = fixture_sources();
        let contexts = config.contexts();
        let mut active = contexts[0].id.clone();
        active.name = "production-".repeat(12);
        let results = Results::new(
            &contexts,
            &[],
            &HashSet::new(),
            "stg",
            &mut Matcher::new(Config::DEFAULT),
        );
        let mut terminal = test_terminal(36, 12);
        for (active, right) in [(Some(&active), "…"), (None, "Current: None")] {
            let picker = Picker::new(&MOCHA, &contexts, &config, active);
            let frame = terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &picker,
                        &results,
                        &mut ListState::default().with_selected(Some(0)),
                        &mut Matcher::new(Config::DEFAULT),
                        View {
                            query: "stg",
                            details: false,
                            confirmation: None,
                            certificates: [Status::Unknown; 3],
                        },
                    );
                })
                .unwrap();
            let rows = lines(frame.buffer);
            assert!(rows[1].trim_start().starts_with(concat!(
                "kshift v",
                env!("CARGO_PKG_VERSION"),
                " "
            )));
            assert!(rows[1].trim_end().ends_with(right));
            assert!(!rows[1].contains("staging"));
            assert_eq!(
                frame.buffer.cell((34, 1)).unwrap().fg,
                if active.is_some() {
                    MOCHA.success
                } else {
                    MOCHA.muted
                }
            );
        }
    }

    #[test]
    fn confirmation_ignores_enter_and_dims_the_unchanged_underlying_layout() {
        for (code, expected) in [
            (KeyCode::Enter, None),
            (KeyCode::Tab, None),
            (KeyCode::Down, None),
            (KeyCode::Char('Y'), Some(true)),
            (KeyCode::Char('N'), Some(false)),
            (KeyCode::Esc, Some(false)),
        ] {
            assert_eq!(
                confirmation_key(KeyEvent::new(code, KeyModifiers::NONE)),
                expected
            );
        }
        assert_eq!(
            confirmation_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::SUPER)),
            None
        );
        let config = fixture_sources();
        let contexts = config.contexts();
        let picker = Picker::new(&MOCHA, &contexts, &config, None);
        let results = Results::new(
            &contexts,
            &[],
            &HashSet::new(),
            "stg",
            &mut Matcher::new(Config::DEFAULT),
        );
        let mut terminal = test_terminal(80, 22);
        let mut list = ListState::default().with_selected(Some(0));
        let frame = terminal
            .draw(|frame| {
                draw(
                    frame,
                    &picker,
                    &results,
                    &mut list,
                    &mut Matcher::new(Config::DEFAULT),
                    View {
                        query: "stg",
                        details: true,
                        confirmation: Some("staging"),
                        certificates: [Status::Unknown; 3],
                    },
                );
            })
            .unwrap();
        let rows = lines(frame.buffer);
        assert!(rows[3].contains("❯ stg"));
        assert!(rows[5].contains("› staging"));
        assert!(rows.iter().any(|row| row.contains("Confirm switch")));
        assert!(rows.iter().any(|row| row.contains("Switch to staging?")));
        assert!(
            frame
                .buffer
                .cell((1, 3))
                .unwrap()
                .modifier
                .contains(Modifier::DIM)
        );
        assert_eq!(list.selected(), Some(0));
    }

    #[test]
    fn details_use_value_columns_until_the_panel_is_too_narrow() {
        let config = fixture_sources();
        let contexts = config.contexts();
        let picker = Picker::new(&MOCHA, &contexts, &config, None);
        let staging = contexts
            .iter()
            .find(|context| context.id.name == "staging")
            .unwrap();
        let server = "https://127.0.0.1:26443";
        let mut terminal = test_terminal(72, 18);
        for (width, height, stacked) in [
            (72, 18, false),
            (72, 40, false),
            (42, 24, false),
            (34, 24, false),
            (33, 36, true),
            (26, 36, true),
            (72, 18, false),
        ] {
            terminal.backend_mut().resize(width, height);
            terminal.autoresize().unwrap();
            let frame = terminal
                .draw(|frame| {
                    draw_details(
                        frame,
                        &picker,
                        Some(staging),
                        frame.area(),
                        [Status::NotConfigured; 3],
                    );
                })
                .unwrap();
            let rows = lines(frame.buffer);
            let api = rows
                .iter()
                .position(|row| row.starts_with("API Server"))
                .unwrap();
            let namespace = rows
                .iter()
                .position(|row| row.starts_with("Namespace"))
                .unwrap();
            if stacked {
                assert_eq!(rows[api].trim_end(), "API Server");
                assert_eq!(rows[api + 1].trim_end(), server);
                assert_eq!(rows[namespace].trim_end(), "Namespace");
                assert_eq!(rows[namespace + 1].trim_end(), "monitoring");
            } else {
                let value_x = "Client certificate  ".len();
                let (first, remaining) =
                    server.split_at(server.len().min(usize::from(width) - value_x));
                assert_eq!(rows[api][value_x..].trim_end(), first);
                if !remaining.is_empty() {
                    assert_eq!(&rows[api + 1][..value_x], " ".repeat(value_x));
                    assert_eq!(rows[api + 1][value_x..].trim_end(), remaining);
                    assert_eq!(
                        frame
                            .buffer
                            .cell((value_x as u16, (api + 1) as u16))
                            .unwrap()
                            .fg,
                        MOCHA.text
                    );
                }
                assert_eq!(rows[namespace][value_x..].trim_end(), "monitoring");
                assert!(
                    rows.iter()
                        .any(|row| row.contains("Client certificate  Not configured"))
                );
            }
        }
    }

    #[test]
    fn details_show_only_the_server_origin_and_clear_on_group_selection() {
        let runtime = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/.runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        let home = tempfile::tempdir_in(runtime).unwrap();
        let source = home.path().join("kubeconfig.yaml");
        let name = "監視".repeat(80);
        std::fs::write(
            &source,
            format!(
                r#"
clusters:
  - name: demo
    cluster:
      server: https://fixture-user:fixture-password@example.test:6443/path?token=fixture-query
contexts:
  - name: "{name}"
    context: {{cluster: demo, namespace: "{name}", user: demo}}
users:
  - name: demo
    user: {{token: fixture-bearer}}
"#
            ),
        )
        .unwrap();
        let config = Sources::load(source.as_os_str()).unwrap();
        let contexts = config.contexts();
        let picker = Picker::new(&MOCHA, &contexts, &config, None);
        let groups = [ContextGroup {
            name: "demo",
            automatic: false,
            contexts: contexts.iter().collect(),
        }];
        let results = Results::new(
            &contexts,
            &groups,
            &HashSet::new(),
            &name,
            &mut Matcher::new(Config::DEFAULT),
        );
        let mut list = ListState::default().with_selected(Some(1));
        let mut terminal = test_terminal(120, 26);
        let mut render = || {
            let frame = terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &picker,
                        &results,
                        &mut list,
                        &mut Matcher::new(Config::DEFAULT),
                        View {
                            query: &name,
                            details: true,
                            confirmation: None,
                            certificates: [Status::NotConfigured; 3],
                        },
                    );
                })
                .unwrap();
            lines(frame.buffer).join("\n")
        };
        let rendered = render();
        assert!(rendered.contains("https://example.test:6443"));
        assert!(rendered.contains("Bearer token"));
        assert!(rendered.contains("Client certificate  Not configured"));
        for value in ["fixture-password", "fixture-query", "fixture-bearer"] {
            assert!(!rendered.contains(value));
        }
        list.select(Some(0));
        let frame = terminal
            .draw(|frame| {
                draw(
                    frame,
                    &picker,
                    &results,
                    &mut list,
                    &mut Matcher::new(Config::DEFAULT),
                    View {
                        query: &name,
                        details: true,
                        confirmation: None,
                        certificates: [Status::NotConfigured; 3],
                    },
                );
            })
            .unwrap();
        let rendered = lines(frame.buffer).join("\n");
        assert!(rendered.contains("No context selected") && !rendered.contains("example.test"));
    }

    #[test]
    fn certificate_labels_use_semantic_colors_and_fit_compact_columns() {
        for (status, width, expected, color) in [
            (
                Status::Valid(31 * SECONDS_PER_DAY),
                30,
                "✓ Valid · 31 days left",
                MOCHA.success,
            ),
            (
                Status::ExpiresSoon(SECONDS_PER_DAY),
                30,
                "! Expires in 1 day",
                MOCHA.warning,
            ),
            (
                Status::ExpiresSoon(3 * 3_600),
                20,
                "! Expires in 3h",
                MOCHA.warning,
            ),
            (
                Status::ExpiresSoon(1),
                30,
                "! Expires in <1 minute",
                MOCHA.warning,
            ),
            (
                Status::Expired(SECONDS_PER_DAY),
                20,
                "✕ Expired · 1d ago",
                MOCHA.error,
            ),
            (Status::Expired(0), 30, "✕ Expired · just now", MOCHA.error),
            (Status::NotConfigured, 20, "Not configured", MOCHA.muted),
            (Status::Unknown, 20, "Unknown", MOCHA.muted),
        ] {
            let line = certificate_line(&MOCHA, status, width);
            assert_eq!(line.spans[0].content, expected);
            assert_eq!(line.style.fg, Some(color));
            assert!(line.width() <= usize::from(width));
        }
    }
}

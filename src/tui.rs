use nucleo_matcher::pattern::{AtomKind, CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Padding, Paragraph, Wrap,
};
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Browse,
    Search,
    Help,
}

struct Picker<'a> {
    theme: &'static Palette,
    contexts: &'a [ContextSummary],
    config: &'a Sources,
    active: Option<(&'a ContextId, &'a str)>,
    isolated: bool,
    cluster_count: usize,
}

struct ContextGroup<'a> {
    name: &'a str,
    automatic: bool,
    contexts: Vec<&'a ContextSummary>,
}

fn search_contexts<'a>(
    contexts: &'a [ContextSummary],
    query: &str,
    matcher: &mut Matcher,
) -> Vec<&'a ContextSummary> {
    let pattern = Pattern::new(
        query,
        CaseMatching::Ignore,
        Normalization::Smart,
        AtomKind::Fuzzy,
    );
    let mut buffer = Vec::new();
    let mut matches: Vec<_> = contexts
        .iter()
        .filter_map(|context| {
            let name = Utf32Str::new(&context.id.name, &mut buffer);
            pattern.score(name, matcher).map(|score| (context, score))
        })
        .collect();
    matches.sort_by_key(|&(_, score)| Reverse(score));
    matches.into_iter().map(|(context, _)| context).collect()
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
    Context(&'a ContextSummary),
}

impl<'a> Row<'a> {
    fn context(self) -> Option<&'a ContextSummary> {
        match self {
            Self::Context(context) => Some(context),
            Self::Group { .. } => None,
        }
    }
}

struct Results<'a> {
    count: usize,
    rows: Vec<Row<'a>>,
}

impl<'a> Results<'a> {
    fn new(
        matches: &[&'a ContextSummary],
        groups: &[ContextGroup<'a>],
        collapsed: &HashSet<usize>,
        searching: bool,
    ) -> Self {
        let rows = if groups.is_empty() {
            matches
                .iter()
                .map(|&context| Row::Context(context))
                .collect()
        } else {
            let ranks: HashMap<_, _> = matches
                .iter()
                .enumerate()
                .map(|(rank, context)| (&context.id, rank))
                .collect();
            let mut rows = Vec::new();
            for (index, group) in groups.iter().enumerate() {
                let mut contexts: Vec<_> = group
                    .contexts
                    .iter()
                    .filter_map(|&context| ranks.get(&context.id).map(|&rank| (context, rank)))
                    .collect();
                if contexts.is_empty() {
                    continue;
                }
                let expanded = searching || !collapsed.contains(&index);
                rows.push(Row::Group {
                    index,
                    name: group.name,
                    automatic: group.automatic,
                    count: contexts.len(),
                    expanded,
                });
                if expanded {
                    if searching {
                        contexts.sort_unstable_by_key(|&(_, rank)| rank);
                    }
                    rows.extend(
                        contexts
                            .into_iter()
                            .map(|(context, _)| Row::Context(context)),
                    );
                }
            }
            rows
        };
        Self {
            count: matches.len(),
            rows,
        }
    }

    fn grouped(&self) -> bool {
        matches!(self.rows.first(), Some(Row::Group { .. }))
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
    let picker = Picker {
        theme: settings.theme,
        contexts: &contexts,
        config: &config,
        active: session
            .as_ref()
            .map(|(id, namespace, _)| (id, namespace.as_str())),
        isolated: session.is_some(),
        cluster_count: contexts
            .iter()
            .filter(|context| !context.cluster.is_empty())
            .map(|context| (&context.id.source, &context.cluster))
            .collect::<HashSet<_>>()
            .len(),
    };
    with_terminal(|terminal| choose(terminal, &picker, &settings.groups))?
        .map(|id| config.select(&id).map(|config| (id, config)))
        .transpose()
}

fn with_terminal<T>(run: impl FnOnce(&mut DefaultTerminal) -> io::Result<T>) -> io::Result<T> {
    let selection = ratatui::try_init().and_then(|mut terminal| run(&mut terminal));
    let restored = ratatui::try_restore();
    selection.and_then(|selected| restored.map(|()| selected))
}

pub(crate) fn confirm_switch(theme: &Palette, name: &str, group: &str) -> io::Result<bool> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "protected context requires confirmation in an interactive terminal",
        ));
    }

    with_terminal(|terminal| {
        loop {
            terminal.draw(|frame| draw_confirmation(theme, frame, name, group))?;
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
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return None;
    }
    match key.code {
        KeyCode::Char('y') => Some(true),
        KeyCode::Char('n') | KeyCode::Esc => Some(false),
        _ => None,
    }
}

fn draw_confirmation(theme: &Palette, frame: &mut Frame<'_>, name: &str, group: &str) {
    let screen = frame.area();
    let width = screen.width.min(58);
    let height = screen.height.min(8);
    let area = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let block = panel(theme, " Confirm context switch ")
        .style(Style::default().fg(theme.text).bg(theme.background));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [message, actions] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(inner);
    frame.render_widget(
        Paragraph::new(vec![
            Line::from(format!("Switch to context \"{}\"?", name.escape_debug())),
            Line::styled(
                format!("Protected group: {}", group.escape_debug()),
                Style::default().fg(theme.warning),
            ),
        ])
        .wrap(Wrap { trim: false }),
        message,
    );
    frame.render_widget(
        Line::from(vec![
            Span::styled("[y]", Style::default().fg(theme.accent)),
            Span::raw(" Confirm    "),
            Span::styled("[n/Esc]", Style::default().fg(theme.accent)),
            Span::raw(" Cancel"),
        ]),
        actions,
    );
}

fn choose(
    terminal: &mut DefaultTerminal,
    picker: &Picker<'_>,
    rules: &[Group],
) -> io::Result<Option<ContextId>> {
    let mut query = String::new();
    let mut mode = Mode::Browse;
    let groups = context_groups(rules, picker.contexts);
    let mut collapsed = HashSet::new();
    let mut pending: Option<(&ContextId, &str)> = None;
    let initial: Vec<_> = picker.contexts.iter().collect();
    let mut index = picker
        .active
        .and_then(|(name, _)| {
            Results::new(&initial, &groups, &collapsed, false)
                .rows
                .iter()
                .position(|row| row.context().is_some_and(|context| &context.id == name))
        })
        .unwrap_or_default();
    let mut list = ListState::default();
    let mut certificate_cache = HashMap::new();
    let mut checked_minute = None;
    let mut matcher = Matcher::new(Config::DEFAULT);

    loop {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs() as i64);
        let minute = now.div_euclid(60);
        if checked_minute != Some(minute) {
            certificate_cache.clear();
            checked_minute = Some(minute);
        }
        let matches;
        let visible = if query.is_empty() {
            &initial
        } else {
            matches = search_contexts(picker.contexts, &query, &mut matcher);
            &matches
        };
        let results = Results::new(visible, &groups, &collapsed, !query.is_empty());
        index = index.min(results.rows.len().saturating_sub(1));
        list.select((!results.rows.is_empty()).then_some(index));
        let selected = results.rows.get(index).copied();
        let certificates =
            selected
                .and_then(Row::context)
                .map_or([Status::NotConfigured; 3], |context| {
                    *certificate_cache.entry(&context.id).or_insert_with(|| {
                        picker
                            .config
                            .resolve(&context.id)
                            .map_or([Status::Unknown; 3], |resolved| {
                                resolved.certificates(&context.id.source, now)
                            })
                    })
                });
        let mut page_size = 1;
        terminal.draw(|frame| {
            page_size = usize::from(
                draw(
                    frame,
                    picker,
                    &query,
                    &results,
                    &mut list,
                    if pending.is_some() && mode == Mode::Search {
                        Mode::Browse
                    } else {
                        mode
                    },
                    certificates,
                )
                .max(1),
            );
            if let Some((name, group)) = pending {
                draw_confirmation(picker.theme, frame, &name.name, group);
            }
        })?;

        let key = match event::read()? {
            Event::Resize(_, _) => {
                terminal.autoresize()?;
                continue;
            }
            Event::Key(key) => key,
            _ => continue,
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if matches!(key.code, KeyCode::Char('c' | 'C'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return Ok(None);
        }
        if let Some((name, _)) = pending {
            match confirmation_key(key) {
                Some(true) => return Ok(Some(name.clone())),
                Some(false) => pending = None,
                None => {}
            }
            continue;
        }
        if mode == Mode::Help {
            match key.code {
                KeyCode::Esc | KeyCode::Char('?') => mode = Mode::Browse,
                KeyCode::Char('q') if plain => return Ok(None),
                _ => {}
            }
            continue;
        }

        match key.code {
            KeyCode::Esc if mode == Mode::Search => {
                query.clear();
                mode = Mode::Browse;
                index = 0;
            }
            KeyCode::Char('q') if plain && mode == Mode::Browse => return Ok(None),
            KeyCode::Char('?') if plain && mode == Mode::Browse => mode = Mode::Help,
            KeyCode::Char('/') if plain && mode == Mode::Browse => mode = Mode::Search,
            KeyCode::Char(' ') if plain && mode == Mode::Browse && !groups.is_empty() => {
                if let Some(Row::Group { index, .. }) = selected
                    && !collapsed.remove(&index)
                {
                    collapsed.insert(index);
                }
            }
            KeyCode::Enter => {
                if let Some(context) = selected.and_then(Row::context) {
                    if let Some(group) = protected_group(rules, &context.id.name) {
                        pending = Some((&context.id, group));
                        continue;
                    }
                    return Ok(Some(context.id.clone()));
                }
            }
            KeyCode::Up => index = index.saturating_sub(1),
            KeyCode::Down => index = (index + 1).min(results.rows.len().saturating_sub(1)),
            KeyCode::PageUp => index = index.saturating_sub(page_size),
            KeyCode::PageDown => {
                index = index
                    .saturating_add(page_size)
                    .min(results.rows.len().saturating_sub(1));
            }
            KeyCode::Backspace if mode == Mode::Search => {
                query.pop();
                index = usize::from(!query.is_empty() && !groups.is_empty());
            }
            KeyCode::Char(character) if plain && mode == Mode::Search => {
                query.push(character);
                index = usize::from(!groups.is_empty());
            }
            _ => {}
        }
    }
}

fn panel(theme: &Palette, title: &'static str) -> Block<'static> {
    Block::bordered()
        .title(Span::styled(title, Style::default().fg(theme.accent)))
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme.border))
        .padding(Padding::horizontal(1))
}

fn content_panel(theme: &Palette, title: &'static str, width: u16) -> Block<'static> {
    panel(theme, title)
        .title_style(
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )
        .padding(Padding::horizontal(if width >= 8 { 2 } else { 1 }))
}

fn panel_areas(area: Rect) -> [Rect; 2] {
    if area.width < 24 {
        return [area, Rect::default()];
    }
    Layout::horizontal([Constraint::Ratio(1, 3), Constraint::Fill(1)])
        .spacing(2)
        .areas(area)
}

fn draw(
    frame: &mut Frame<'_>,
    picker: &Picker<'_>,
    query: &str,
    results: &Results<'_>,
    list: &mut ListState,
    mode: Mode,
    certificates: [Status; 3],
) -> u16 {
    let theme = picker.theme;
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().fg(theme.text).bg(theme.background)),
        area,
    );
    let area = area.inner(Margin::new(
        if area.width >= 24 { 2 } else { 0 },
        u16::from(area.height >= 20),
    ));
    let footer_height = match area.height {
        10.. => 3,
        5.. => 1,
        _ => 0,
    };
    let [header, _, content, _, footer] = Layout::vertical([
        Constraint::Length(u16::from(area.height >= 5)),
        Constraint::Length(u16::from(area.height >= 15)),
        Constraint::Fill(1),
        Constraint::Length(u16::from(if mode == Mode::Help {
            footer_height == 3
        } else {
            footer_height == 1
        })),
        Constraint::Length(footer_height),
    ])
    .areas(area);

    let title_line = Line::from(vec![
        Span::styled("⇄ ", Style::default().fg(theme.accent)),
        Span::styled(
            "kshift",
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            concat!(" v", env!("CARGO_PKG_VERSION")),
            Style::default().fg(theme.version),
        ),
    ]);
    let [title, current] = Layout::horizontal([
        Constraint::Length(title_line.width() as u16 + 2),
        Constraint::Fill(1),
    ])
    .areas(header);
    frame.render_widget(title_line, title);
    let status = picker.active.map_or_else(
        || Line::styled("No active session", Style::default().fg(theme.muted)),
        |(id, namespace)| {
            Line::styled(
                format!(
                    "● {} / {}",
                    id.name.escape_debug(),
                    namespace.escape_debug()
                ),
                Style::default().fg(theme.success),
            )
        },
    );
    frame.render_widget(status.right_aligned(), current);

    let page_height = if mode == Mode::Help {
        let mut shortcuts = vec![
            ("↑ / ↓", "Move between contexts"),
            ("PgUp / PgDn", "Move one page"),
            ("Enter", "Switch to the selected context"),
            ("/", "Start a search"),
            ("Backspace", "Remove a search character"),
            ("Esc", "Clear search"),
            ("Esc / ?", "Close help"),
            ("q", "Quit the picker"),
        ];
        if results.grouped() {
            shortcuts.insert(2, ("Space", "Toggle the selected group"));
        }
        let lines: Vec<_> = shortcuts
            .into_iter()
            .map(|(key, description)| Line::from(format!("{key:<14}{description}")))
            .collect();
        frame.render_widget(Paragraph::new(lines).block(panel(theme, " Help ")), content);
        0
    } else {
        let [names, details] = panel_areas(content);
        let selected = list
            .selected()
            .and_then(|index| results.rows.get(index))
            .copied();
        let rows = draw_contexts(
            frame,
            picker,
            results,
            list,
            names,
            (mode == Mode::Search).then_some(query),
        );
        if !details.is_empty() {
            if matches!(selected, Some(Row::Group { .. })) {
                frame.render_widget(
                    content_panel(theme, " Context details ", details.width),
                    details,
                );
            } else {
                draw_details(
                    frame,
                    picker,
                    selected.and_then(Row::context),
                    details,
                    certificates,
                );
            }
        }
        rows
    };

    draw_footer(theme, frame, footer, picker.isolated, results.grouped());
    page_height
}

fn draw_footer(theme: &Palette, frame: &mut Frame<'_>, area: Rect, isolated: bool, grouped: bool) {
    let area = if area.height == 3 && area.width >= 4 {
        let block = panel(theme, "");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    let status = if isolated { "● Session isolated" } else { "" };
    let status_width = Line::from(status).width() as u16;
    let [left, right] = Layout::horizontal([
        Constraint::Length(status_width.min(area.width.saturating_sub(8))),
        Constraint::Fill(1),
    ])
    .spacing(u16::from(isolated && area.width >= status_width + 10))
    .areas(area);
    frame.render_widget(
        Line::styled(status, Style::default().fg(theme.success)),
        left,
    );

    let mut keys = vec![
        ("↑↓", " Navigate"),
        ("Enter", " Switch"),
        ("/", " Search"),
        ("?", " Help"),
        ("q", " Quit"),
    ];
    if grouped {
        keys.insert(2, ("Space", " Toggle"));
    }
    let line = |keys: &[(&'static str, &'static str)], spacing: &'static str| {
        let mut spans = Vec::new();
        for (index, &(key, label)) in keys.iter().enumerate() {
            if index > 0 {
                spans.push(Span::raw(spacing));
            }
            spans.extend(shortcut(theme, key, label));
        }
        Line::from(spans)
    };
    let mut hints = line(&keys, "  ");
    if hints.width() > usize::from(right.width) {
        for (key, label) in &mut keys {
            if *key != "/" && *key != "q" {
                *label = "";
            }
        }
        hints = line(&keys, " ");
    }
    if hints.width() > usize::from(right.width) {
        keys.last_mut().unwrap().1 = "";
        hints = line(&keys, " ");
    }
    if hints.width() > usize::from(right.width) {
        hints = line(&[("/", " Search"), ("q", " Quit")], " ");
    }
    frame.render_widget(hints.right_aligned(), right);
}

fn shortcut(theme: &Palette, key: &'static str, label: &'static str) -> [Span<'static>; 2] {
    [
        Span::styled(
            key,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(label, Style::default().fg(theme.text)),
    ]
}

fn draw_search(theme: &Palette, frame: &mut Frame<'_>, area: Rect, query: &str, count: String) {
    let area = if area.height == 3 {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        inner
    } else {
        area
    };
    let [prefix, input, total] = Layout::horizontal([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(count.len() as u16 + 1),
    ])
    .areas(area);
    frame.render_widget(
        Line::styled("/ ", Style::default().fg(theme.accent)),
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
    let label = if query.is_empty() {
        Span::styled("Search contexts...", Style::default().fg(theme.muted))
    } else {
        text
    };
    frame.render_widget(
        Paragraph::new(Line::from(label)).scroll((0, offset.min(usize::from(u16::MAX)) as u16)),
        input,
    );
    if !input.is_empty() {
        frame.set_cursor_position((input.x + width.min(usize::from(visible)) as u16, input.y));
    }
}

fn draw_contexts(
    frame: &mut Frame<'_>,
    picker: &Picker<'_>,
    results: &Results<'_>,
    list: &mut ListState,
    area: Rect,
    query: Option<&str>,
) -> u16 {
    let theme = picker.theme;
    let block = content_panel(theme, " Contexts ", area.width);
    let mut inner = block.inner(area);
    frame.render_widget(block, area);
    if let Some(query) = query {
        let height = if inner.height >= 6 && inner.width >= 8 {
            3
        } else {
            1
        };
        let [search, rows] =
            Layout::vertical([Constraint::Length(height), Constraint::Fill(1)]).areas(inner);
        draw_search(
            theme,
            frame,
            search,
            query,
            format!("{}/{}", results.count, picker.contexts.len()),
        );
        inner = rows;
    }
    let rows = if inner.height >= 3 {
        let [rows, divider, count] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        draw_divider(theme, frame, divider);
        frame.render_widget(
            Line::styled(
                format!(
                    "{} contexts · {} clusters",
                    picker.contexts.len(),
                    picker.cluster_count
                ),
                Style::default().fg(theme.muted),
            ),
            count,
        );
        rows
    } else {
        inner
    };
    if results.rows.is_empty() {
        frame.render_widget(
            Line::styled("No matching contexts", Style::default().fg(theme.muted)),
            rows,
        );
        return rows.height;
    }

    let grouped = results.grouped();
    let mut names = HashSet::new();
    let duplicate_names: HashSet<_> = picker
        .contexts
        .iter()
        .map(|context| context.id.name.as_str())
        .filter(|name| !names.insert(*name))
        .collect();
    let mut positions = Vec::with_capacity(results.rows.len());
    let mut entries = Vec::new();
    let mut items = Vec::new();
    let group_gaps = results.rows[1..]
        .iter()
        .filter(|row| matches!(row, Row::Group { .. }))
        .count();
    let space_groups = results.rows.len() + group_gaps <= usize::from(rows.height);
    for (index, entry) in results.rows.iter().enumerate() {
        if index > 0 && space_groups && matches!(entry, Row::Group { .. }) {
            entries.push(None);
            items.push(ListItem::new(""));
        }
        positions.push(items.len());
        entries.push(Some((index, entry)));
        let selected = list.selected() == Some(index);
        let accent = Style::default().fg(theme.accent);
        let marker = Span::styled(if selected { "▎" } else { " " }, accent);
        let pointer = Span::styled(if selected { "❯ " } else { "  " }, accent);
        let spans = match entry {
            Row::Group {
                name,
                automatic,
                expanded,
                ..
            } => {
                let color = theme.group_color(name, *automatic);
                vec![
                    marker,
                    pointer,
                    Span::styled(
                        if *expanded { "▾ " } else { "▸ " },
                        Style::default().fg(color),
                    ),
                    Span::styled(
                        name.escape_debug().to_string(),
                        Style::default().fg(color).add_modifier(Modifier::BOLD),
                    ),
                ]
            }
            Row::Context(context) => vec![
                marker,
                Span::raw(if grouped { "  " } else { "" }),
                pointer,
                Span::styled(
                    if duplicate_names.contains(context.id.name.as_str()) {
                        let source = context
                            .id
                            .source
                            .file_name()
                            .unwrap_or(context.id.source.as_os_str());
                        format!(
                            "{} · {}",
                            context.id.name.escape_debug(),
                            source.to_string_lossy().escape_debug()
                        )
                    } else {
                        context.id.name.escape_debug().to_string()
                    },
                    Style::default().fg(theme.text),
                ),
            ],
        };
        items.push(ListItem::new(Line::from(spans)));
    }
    let mark_width = if grouped {
        (picker.contexts.len().to_string().len() as u16 + 2).min(rows.width.saturating_sub(6))
    } else if rows.width >= 6 {
        3
    } else {
        0
    };
    let [rows, marks] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(mark_width)]).areas(rows);
    let max_offset = items.len().saturating_sub(usize::from(rows.height));
    let mut visual = ListState::default()
        .with_offset(
            positions
                .get(list.offset())
                .copied()
                .unwrap_or(0)
                .min(max_offset),
        )
        .with_selected(
            list.selected()
                .and_then(|index| positions.get(index).copied()),
        );
    frame.render_stateful_widget(
        List::new(items).highlight_style(
            Style::default()
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        ),
        rows,
        &mut visual,
    );
    let visible = entries
        .iter()
        .skip(visual.offset())
        .take(usize::from(rows.height));
    *list.offset_mut() = entries
        .iter()
        .skip(visual.offset())
        .flatten()
        .next()
        .map_or(0, |(index, _)| *index);
    let mut page_size = rows.height;
    for (line, entry) in visible.enumerate() {
        let Some((index, entry)) = entry else {
            page_size = page_size.saturating_sub(1);
            continue;
        };
        let (mark, color) = match entry {
            Row::Group { count, .. } => (format!("{count} "), theme.muted),
            Row::Context(context) if picker.active.is_some_and(|(id, _)| id == &context.id) => {
                (" ✓ ".into(), theme.success)
            }
            Row::Context(_) => (String::new(), theme.text),
        };
        let mut style = Style::default().fg(color);
        if list.selected() == Some(*index) {
            style = style.bg(theme.surface);
        }
        let y = marks.y + line as u16;
        frame.render_widget(
            Line::styled(mark, style).right_aligned(),
            Rect::new(marks.x, y, marks.width, 1),
        );
    }
    page_size
}

fn draw_divider(theme: &Palette, frame: &mut Frame<'_>, area: Rect) {
    frame.render_widget(
        Block::new()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(theme.surface)),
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
    let block = content_panel(theme, " Context details ", area.width);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some(context) = selected else {
        frame.render_widget(
            Line::styled("No context selected", Style::default().fg(theme.muted)),
            inner,
        );
        return;
    };
    let active = picker.active.is_some_and(|(id, _)| id == &context.id);
    let status = if active {
        "✓ Current context"
    } else {
        "Not active"
    };
    let status_color = if active { theme.success } else { theme.muted };
    let name = context.id.name.escape_debug().to_string();
    let status_width = Line::from(status).width() as u16;
    let stacked = inner.height >= 2
        && Span::raw(name.as_str()).width() + usize::from(status_width) + 1
            > usize::from(inner.width);
    let title_height = 1 + u16::from(stacked);
    let [title, body] =
        Layout::vertical([Constraint::Length(title_height), Constraint::Fill(1)]).areas(inner);
    let [name_area, status_area] = if stacked {
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(title)
    } else {
        Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(status_width.min(title.width.saturating_sub(2))),
        ])
        .spacing(1)
        .areas(title)
    };
    frame.render_widget(
        Line::styled(
            fit_text(&name, name_area.width, false),
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        name_area,
    );
    frame.render_widget(
        Line::styled(
            fit_text(status, status_area.width, false),
            Style::default().fg(status_color),
        )
        .right_aligned(),
        status_area,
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

    let gap = if body.width >= 3 { 2 } else { 0 };
    let [labels, values] = Layout::horizontal([
        Constraint::Length(18.min((body.width - gap) / 2)),
        Constraint::Fill(1),
    ])
    .spacing(gap)
    .areas(body);
    let home = std::env::var_os("HOME");
    let source = display_path(
        &context.id.source,
        home.as_deref().map(std::path::Path::new),
        values.width,
    );
    let fields = [
        (
            Some("IDENTITY"),
            "Source",
            Line::styled(source, Style::default().fg(theme.sky)),
        ),
        (
            Some("CLUSTER"),
            "Cluster",
            Line::styled(
                resolved.cluster.name.escape_debug().to_string(),
                Style::default().fg(theme.text),
            ),
        ),
        (
            None,
            "API Server",
            Line::styled(
                fit_text(&server, values.width, false),
                Style::default().fg(server_color),
            ),
        ),
        (
            None,
            "Namespace",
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
        ),
        (
            Some("AUTHENTICATION"),
            "User",
            resolved.user.map_or_else(
                || Line::styled("Not configured", Style::default().fg(theme.muted)),
                |user| {
                    Line::styled(
                        user.name.escape_debug().to_string(),
                        Style::default().fg(theme.text),
                    )
                },
            ),
        ),
        (
            None,
            "Auth",
            Line::styled(
                auth,
                Style::default().fg(if auth == "Not configured" {
                    theme.muted
                } else {
                    theme.text
                }),
            ),
        ),
        (
            Some("CERTIFICATES"),
            "Cluster CA",
            certificate_line(theme, certificates[0], values.width),
        ),
        (
            None,
            "OIDC CA",
            certificate_line(theme, certificates[1], values.width),
        ),
        (
            None,
            "Client certificate",
            certificate_line(theme, certificates[2], values.width),
        ),
    ];
    let sections = fields
        .iter()
        .filter(|(section, _, _)| section.is_some())
        .count();
    let height = usize::from(body.height);
    let headings = height >= fields.len() + sections;
    let rules = height >= fields.len() + 2 * sections;
    let mut y = body.y;
    for (section, label, value) in fields {
        if let Some(section) = section.filter(|_| headings) {
            if rules {
                draw_divider(theme, frame, Rect::new(body.x, y, body.width, 1));
                y += 1;
            }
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
            Line::styled(label, Style::default().fg(theme.detail_label)),
            Rect::new(labels.x, y, labels.width, 1),
        );
        frame.render_widget(value, Rect::new(values.x, y, values.width, 1));
        y += 1;
    }
}

fn display_path(path: &std::path::Path, home: Option<&std::path::Path>, width: u16) -> String {
    let relative = home
        .filter(|home| home.is_absolute())
        .and_then(|home| path.strip_prefix(home).ok());
    let display = match relative {
        Some(path) if path.as_os_str().is_empty() => "~".into(),
        Some(path) => format!("~/{}", path.to_string_lossy().escape_debug()),
        None => path.to_string_lossy().escape_debug().to_string(),
    };
    if Span::raw(display.as_str()).width() <= usize::from(width) {
        return display;
    }
    if relative.is_some()
        && let Some(file) = path.file_name()
    {
        let shortened = format!("~/…/{}", file.to_string_lossy().escape_debug());
        if Span::raw(shortened.as_str()).width() <= usize::from(width) {
            return shortened;
        }
    }
    fit_text(&display, width, true)
}

fn fit_text(text: &str, width: u16, keep_end: bool) -> String {
    if Span::raw(text).width() <= usize::from(width) {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut available = usize::from(width - 1);
    let mut chars = text.chars();
    let mut kept = String::new();
    while let Some(character) = if keep_end {
        chars.next_back()
    } else {
        chars.next()
    } {
        let size = Span::raw(character.encode_utf8(&mut [0; 4]) as &str).width();
        if size > available {
            break;
        }
        available -= size;
        kept.push(character);
    }
    if keep_end {
        format!("…{}", kept.chars().rev().collect::<String>())
    } else {
        format!("{kept}…")
    }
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
        Status::Unknown => ("Unknown".into(), theme.muted),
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
    use std::env;

    use ratatui::Terminal;
    use ratatui::backend::{Backend, TestBackend};

    use super::*;
    use crate::theme::MOCHA;

    #[test]
    fn picker_marks_only_the_active_source_for_duplicate_names() {
        let sources = env::join_paths(["tests/fixtures/a.yaml", "tests/fixtures/b.yaml"]).unwrap();
        let config = Sources::load(&sources).unwrap();
        let contexts = config.contexts();
        let picker = Picker {
            theme: &MOCHA,
            contexts: &contexts,
            config: &config,
            active: Some((&contexts[1].id, "default")),
            isolated: true,
            cluster_count: 2,
        };
        let matches: Vec<_> = contexts.iter().collect();
        let results = Results::new(&matches, &[], &HashSet::new(), false);
        let mut list = ListState::default().with_selected(Some(0));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let frame = terminal
            .draw(|frame| {
                draw(
                    frame,
                    &picker,
                    "",
                    &results,
                    &mut list,
                    Mode::Browse,
                    [Status::Unknown; 3],
                );
            })
            .unwrap();
        let rows: Vec<String> = frame
            .buffer
            .content()
            .chunks(100)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect();
        let first = rows
            .iter()
            .find(|row| row.contains("dev · a.yaml"))
            .unwrap();
        let second = rows
            .iter()
            .find(|row| row.contains("dev · b.yaml"))
            .unwrap();
        assert!(first.contains('▎') && first.contains('❯') && !first.contains('✓'));
        assert!(second.contains('✓') && !second.contains('❯'));
        let columns = [first, second].map(|row| row[..row.find("dev ·").unwrap()].chars().count());
        assert_eq!(columns[0], columns[1]);
        let buffer = frame.buffer;
        let marker = buffer.cell((5, 4)).unwrap();
        assert_eq!((marker.fg, marker.bg), (MOCHA.accent, MOCHA.surface));
        assert_eq!(buffer.cell((columns[0] as u16, 4)).unwrap().fg, MOCHA.text);

        list.select(Some(1));
        let frame = terminal
            .draw(|frame| {
                draw(
                    frame,
                    &picker,
                    "",
                    &results,
                    &mut list,
                    Mode::Browse,
                    [Status::Unknown; 3],
                );
            })
            .unwrap();
        for (y, symbol) in [(4, " "), (5, "▎")] {
            assert_eq!(frame.buffer.cell((5, y)).unwrap().symbol(), symbol);
            assert_eq!(
                frame.buffer.cell((columns[0] as u16, y)).unwrap().symbol(),
                "d"
            );
        }
    }

    #[test]
    fn fuzzy_search_matches_skipped_letters_and_ranks_duplicate_names_stably() {
        let sources = env::join_paths(["tests/fixtures/a.yaml", "tests/fixtures/b.yaml"]).unwrap();
        let mut contexts = Sources::load(&sources).unwrap().contexts();
        let mut matcher = Matcher::new(Config::DEFAULT);
        let matches = search_contexts(&contexts, "STG", &mut matcher);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].id.name, "staging");
        assert!(search_contexts(&contexts, "zzz", &mut matcher).is_empty());

        let mut lower_ranked = contexts.pop().unwrap();
        assert_eq!(lower_ranked.id.name, "staging");
        lower_ranked.id.name = "de-v".into();
        contexts.insert(0, lower_ranked);
        let matches = search_contexts(&contexts, "DEV", &mut matcher);
        assert_eq!(
            matches
                .iter()
                .map(|context| &context.id)
                .collect::<Vec<_>>(),
            [&contexts[1].id, &contexts[2].id, &contexts[0].id]
        );
    }

    #[test]
    fn grouped_search_expands_results_without_changing_collapse_or_unique_counts() {
        let sources = env::join_paths(["tests/fixtures/a.yaml", "tests/fixtures/b.yaml"]).unwrap();
        let contexts = Sources::load(&sources).unwrap().contexts();
        let matches: Vec<_> = contexts.iter().collect();
        let groups = [
            ContextGroup {
                name: "all",
                automatic: false,
                contexts: matches.clone(),
            },
            ContextGroup {
                name: "also dev",
                automatic: false,
                contexts: vec![&contexts[1]],
            },
        ];
        let collapsed = HashSet::from([0, 1]);
        let browse = Results::new(&matches, &groups, &collapsed, false);
        assert_eq!(browse.count, 3);
        assert!(matches!(
            browse.rows.as_slice(),
            [
                Row::Group {
                    name: "all",
                    count: 3,
                    expanded: false,
                    ..
                },
                Row::Group {
                    name: "also dev",
                    count: 1,
                    expanded: false,
                    ..
                }
            ]
        ));

        let found = Results::new(&[&contexts[1], &contexts[0]], &groups, &collapsed, true);
        assert_eq!(found.count, 2);
        assert_eq!(
            found
                .rows
                .iter()
                .filter_map(|row| row.context())
                .map(|context| &context.id)
                .collect::<Vec<_>>(),
            [&contexts[1].id, &contexts[0].id, &contexts[1].id]
        );
        assert!(Results::new(&[], &groups, &collapsed, true).rows.is_empty());
        assert_eq!(
            Results::new(&matches, &groups, &collapsed, false)
                .rows
                .len(),
            2
        );
        assert!(!Results::new(&matches, &[], &collapsed, false).grouped());
    }

    #[test]
    fn search_only_uses_space_inside_the_context_list() {
        let sources = env::join_paths(["tests/fixtures/a.yaml", "tests/fixtures/b.yaml"]).unwrap();
        let config = Sources::load(&sources).unwrap();
        let contexts = config.contexts();
        let picker = Picker {
            theme: &MOCHA,
            contexts: &contexts,
            config: &config,
            active: Some((&contexts[2].id, "monitoring")),
            isolated: true,
            cluster_count: 2,
        };
        let matches: Vec<_> = contexts.iter().collect();
        let results = Results::new(&matches, &[], &HashSet::new(), false);
        for width in [100, 54] {
            let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
            let mut list = ListState::default().with_selected(Some(0));
            let status = [Status::Valid(284 * SECONDS_PER_DAY); 3];
            let mut right_panel = None;
            let [left, details] = panel_areas(Rect::new(2, 3, width - 4, 17));
            for mode in [Mode::Browse, Mode::Search, Mode::Browse] {
                let frame = terminal
                    .draw(|frame| {
                        draw(frame, &picker, "", &results, &mut list, mode, status);
                    })
                    .unwrap();
                let rows: Vec<_> = frame
                    .buffer
                    .content()
                    .chunks(usize::from(width))
                    .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                    .collect();
                assert!(rows[1].contains("● staging / monitoring"));
                assert!(rows[3].contains("Contexts") && rows[3].contains("Context details"));
                assert!(rows[21].contains("Session isolated") && rows[21].contains("/ Search"));
                assert_eq!(
                    frame
                        .buffer
                        .cell((left.x, left.bottom() - 1))
                        .unwrap()
                        .symbol(),
                    "╰"
                );
                assert_eq!(
                    frame
                        .buffer
                        .cell((details.x, details.bottom() - 1))
                        .unwrap()
                        .symbol(),
                    "╰"
                );
                let right: Vec<_> = (details.y..details.bottom())
                    .flat_map(|y| (details.x..details.right()).map(move |x| (x, y)))
                    .map(|point| frame.buffer.cell(point).unwrap().symbol().to_owned())
                    .collect();
                if let Some(previous) = &right_panel {
                    assert_eq!(&right, previous);
                } else {
                    right_panel = Some(right);
                }
                let rendered = rows.join("\n");
                assert!(rows[4].contains("dev") && rows[4].contains("Not active"));
                let status = frame.buffer.cell((details.right() - 4, 4)).unwrap();
                assert_eq!(
                    (status.symbol(), status.fg, status.bg),
                    ("e", MOCHA.muted, MOCHA.background)
                );
                assert!(rendered.contains("Exec plugin"));
                assert!(rendered.contains("CERTIFICATES"));
                if mode == Mode::Search {
                    assert!(rows[5].contains("3/3"));
                    assert!(rows[5].contains("/ "));
                    assert!(rows[7].contains("❯ dev"));
                    let search_x = left.x + 3;
                    assert_eq!(frame.buffer.cell((search_x, 4)).unwrap().fg, MOCHA.accent);
                    assert_eq!(
                        terminal.backend_mut().get_cursor_position().unwrap(),
                        (search_x + 3, 5).into()
                    );
                } else {
                    assert!(!rendered.contains("3/3"));
                    assert!(rows[4].contains("❯ dev"));
                }
                if width == 100 {
                    assert!(rows[6].contains("Source"));
                    assert!(rows[15].contains("✓ Valid · 284 days left"));
                    let column = |row: &str, value| row[..row.find(value).unwrap()].chars().count();
                    assert_eq!(column(&rows[8], "local-a"), column(&rows[15], "✓ Valid"));
                }
            }
        }
        let picker = Picker {
            theme: &MOCHA,
            active: None,
            isolated: false,
            ..picker
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        let mut list = ListState::default().with_selected(Some(0));
        let frame = terminal
            .draw(|frame| {
                draw(
                    frame,
                    &picker,
                    "",
                    &results,
                    &mut list,
                    Mode::Browse,
                    [Status::NotConfigured; 3],
                );
            })
            .unwrap();
        let rendered: String = frame
            .buffer
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(rendered.contains("No active session"));
        assert!(!rendered.contains("Session isolated"));
        assert!(!rendered.contains('●'));
        assert!(!rendered.contains('✓'));
        assert_eq!(
            display_server("https://user:password@[::1]:6443/path?token=secret").as_deref(),
            Some("https://[::1]:6443")
        );
        let home = std::path::Path::new("/test-home");
        let path = home.join("directory/deep/fixture.yaml");
        assert_eq!(
            display_path(&path, Some(home), 60),
            "~/directory/deep/fixture.yaml"
        );
        assert_eq!(display_path(&path, Some(home), 17), "~/…/fixture.yaml");
        assert!(Span::raw(display_path(&path, Some(home), 8)).width() <= 8);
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

    #[test]
    fn layout_keeps_panels_aligned_inside_the_viewport() {
        for (width, height) in [(100, 16), (54, 18), (54, 5), (11, 6), (4, 2)] {
            let area = Rect::new(1, 2, width, height);
            let [list, details] = panel_areas(area);
            assert!(list.intersection(area) == list);
            if !details.is_empty() {
                assert!(details.intersection(area) == details);
                assert!(list.intersection(details).is_empty());
                assert_eq!(list.y, details.y);
                assert_eq!(list.height, details.height);
                assert!(list.right() < details.x);
            }
        }
    }

    #[test]
    fn picker_adapts_to_the_viewport_and_restores_the_top_group_after_growing() {
        let sources = env::join_paths(["tests/fixtures/a.yaml", "tests/fixtures/b.yaml"]).unwrap();
        let config = Sources::load(&sources).unwrap();
        let contexts = config.contexts();
        let picker = Picker {
            theme: &MOCHA,
            contexts: &contexts,
            config: &config,
            active: Some((&contexts[2].id, "monitoring")),
            isolated: true,
            cluster_count: 2,
        };
        let matches: Vec<_> = contexts.iter().collect();
        let groups = [
            ContextGroup {
                name: "First",
                automatic: false,
                contexts: matches.clone(),
            },
            ContextGroup {
                name: "Second",
                automatic: false,
                contexts: matches.clone(),
            },
            ContextGroup {
                name: "Other",
                automatic: true,
                contexts: vec![&contexts[0], &contexts[2]],
            },
        ];
        let results = Results::new(&matches, &groups, &HashSet::new(), false);
        let selected = Some(results.rows.len() - 1);
        let mut list = ListState::default().with_selected(selected);
        let mut terminal = Terminal::new(TestBackend::new(60, 16)).unwrap();
        for (width, height) in [(60, 16), (100, 24), (80, 24), (120, 32), (140, 35)] {
            terminal.backend_mut().resize(width, height);
            terminal.autoresize().unwrap();
            let frame = terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &picker,
                        "",
                        &results,
                        &mut list,
                        Mode::Browse,
                        [Status::NotConfigured; 3],
                    );
                })
                .unwrap();
            let top = if height >= 20 { 3 } else { 2 };
            let footer = Rect::new(2, height - u16::from(height >= 20) - 3, width - 4, 3);
            let [left, right_panel] = panel_areas(Rect::new(2, top, width - 4, footer.y - top));
            let bottom = footer.y - 1;
            let buffer = frame.buffer;
            let cell = |x, y| buffer.cell((x, y)).unwrap();
            let right = right_panel.x;
            assert_eq!(cell(2, top).symbol(), "╭");
            assert_eq!(cell(right - 3, top).symbol(), "╮");
            assert_eq!(cell(right - 2, top).symbol(), " ");
            assert_eq!(cell(right - 1, top).symbol(), " ");
            for panel in [left, right_panel] {
                assert_eq!(cell(panel.x, panel.y).symbol(), "╭");
                assert_eq!(cell(panel.x, bottom).symbol(), "╰");
                assert_eq!(cell(panel.right() - 1, bottom).symbol(), "╯");
            }
            assert_eq!(cell(footer.x, footer.y).symbol(), "╭");
            assert_eq!(cell(footer.x, footer.bottom() - 1).symbol(), "╰");
            assert!((0..width).all(|x| cell(x, top - 1).symbol() == " "));
            let row = |x, y, end| (x..end).map(|x| cell(x, y).symbol()).collect::<String>();
            let list_row = |y| row(5, y, right - 5);
            assert_eq!(list.selected(), selected);
            assert_eq!(list.offset() == 0, height >= 24);
            assert_eq!(list_row(top + 1).contains("First"), height >= 24);
            if height >= 24 {
                let gap_y = top + 5;
                assert!(list_row(gap_y).trim().is_empty());
                assert!(list_row(bottom - 1).starts_with("3 contexts"));
            }
            assert_eq!(cell(5, bottom - 2).fg, MOCHA.surface);

            let start = right + 3;
            let end = width - 5;
            assert!(row(start, top + 1, end).starts_with("staging"));
            assert!(row(start, top + 1, end).ends_with("✓ Current context"));
            assert_eq!(cell(start, top + 1).fg, MOCHA.text);
            assert!(cell(start, top + 1).modifier.contains(Modifier::BOLD));
            assert_eq!(cell(end - 1, top + 1).fg, MOCHA.success);
            let details: Vec<_> = (top + 2..bottom).map(|y| row(start, y, end)).collect();
            let rules = details.iter().filter(|line| line.starts_with('─')).count();
            assert_eq!(rules, if height >= 32 { 4 } else { 0 });
            let source = details
                .iter()
                .position(|line| line.starts_with("Source"))
                .unwrap();
            assert_eq!(cell(start, top + 2 + source as u16).fg, MOCHA.detail_label);
            if height >= 24 {
                for heading in ["IDENTITY", "CLUSTER", "AUTHENTICATION", "CERTIFICATES"] {
                    let index = details
                        .iter()
                        .position(|line| line.trim_end() == heading)
                        .unwrap();
                    let y = top + 2 + index as u16;
                    assert_eq!(cell(start, y).fg, MOCHA.accent);
                    assert!(cell(start, y).modifier.contains(Modifier::BOLD));
                    if height >= 32 {
                        assert_eq!(row(start, y - 1, end), "─".repeat(usize::from(end - start)));
                        assert_eq!(cell(start, y - 1).fg, MOCHA.surface);
                    }
                }
                for label in [
                    "Source",
                    "Cluster",
                    "API Server",
                    "Namespace",
                    "User",
                    "Auth",
                    "Cluster CA",
                    "OIDC CA",
                    "Client certificate",
                ] {
                    assert!(
                        details
                            .iter()
                            .any(|line| line.starts_with(&format!("{label} ")))
                    );
                }
            }
        }
    }

    #[test]
    fn picker_clips_long_unicode_fields_and_only_displays_the_server_origin() {
        let runtime = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/.runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        let home = tempfile::tempdir_in(runtime).unwrap();
        let source = home.path().join("kubeconfig.yaml");
        let query = "監視".repeat(80);
        std::fs::write(
            &source,
            format!(
                r#"
clusters:
  - name: demo
    cluster:
      server: https://fixture-user:fixture-password@example.test:6443/path?token=fixture-query
contexts:
  - name: "{query}"
    context: {{cluster: demo, namespace: "{query}", user: demo}}
users:
  - name: demo
    user: {{token: fixture-bearer}}
"#
            ),
        )
        .unwrap();
        let config = Sources::load(source.as_os_str()).unwrap();
        let contexts = config.contexts();
        let picker = Picker {
            theme: &MOCHA,
            contexts: &contexts,
            config: &config,
            active: None,
            isolated: false,
            cluster_count: 1,
        };
        let matches: Vec<_> = contexts.iter().collect();
        let results = Results::new(&matches, &[], &HashSet::new(), true);
        let mut list = ListState::default().with_selected(Some(0));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        for width in [100, 54, 28, 100] {
            terminal.backend_mut().resize(width, 24);
            terminal.autoresize().unwrap();
            let frame = terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &picker,
                        &query,
                        &results,
                        &mut list,
                        Mode::Search,
                        [Status::NotConfigured; 3],
                    );
                })
                .unwrap();
            assert_eq!(list.selected(), Some(0));
            let [left, details] = panel_areas(Rect::new(2, 3, width - 4, 17));
            for panel in [left, details] {
                assert_eq!(
                    frame
                        .buffer
                        .cell((panel.right() - 1, panel.bottom() - 1))
                        .unwrap()
                        .symbol(),
                    "╯"
                );
            }
            let rendered: String = frame
                .buffer
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            for value in ["fixture-password", "fixture-query", "fixture-bearer"] {
                assert!(!rendered.contains(value));
            }
            if width == 100 {
                let row = |y| {
                    (details.x + 3..details.right() - 3)
                        .map(|x| frame.buffer.cell((x, y)).unwrap().symbol())
                        .collect::<String>()
                };
                assert!(row(4).starts_with('監'));
                assert!(row(5).ends_with("Not active"));
                assert!(rendered.contains("https://example.test:6443"));
                assert!(rendered.contains("Bearer token"));
            }
        }
    }

    #[test]
    fn resizing_preserves_search_focus_and_selection() {
        let sources = env::join_paths(["tests/fixtures/a.yaml", "tests/fixtures/b.yaml"]).unwrap();
        let config = Sources::load(&sources).unwrap();
        let contexts = config.contexts();
        let query = "staging";
        let picker = Picker {
            theme: &MOCHA,
            contexts: &contexts,
            config: &config,
            active: Some((&contexts[0].id, "default")),
            isolated: false,
            cluster_count: 2,
        };
        let matches: Vec<_> = contexts
            .iter()
            .filter(|context| context.id.name.contains(query))
            .collect();
        let results = Results::new(&matches, &[], &HashSet::new(), true);
        let mut list = ListState::default().with_selected(Some(0));
        let mut terminal = Terminal::new(TestBackend::new(100, 24)).unwrap();
        for (width, height) in [
            (100, 24),
            (100, 13),
            (100, 9),
            (25, 9),
            (3, 2),
            (54, 26),
            (100, 24),
        ] {
            terminal.backend_mut().resize(width, height);
            terminal.autoresize().unwrap();
            let frame = terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &picker,
                        query,
                        &results,
                        &mut list,
                        Mode::Search,
                        [Status::Unknown; 3],
                    );
                })
                .unwrap();
            assert_eq!(frame.area, Rect::new(0, 0, width, height));
            assert_eq!(list.selected(), Some(0));
            if width == 100 {
                let framed_footer = height >= 10;
                let footer_height = if framed_footer { 3 } else { 1 };
                let footer_top = height - u16::from(height >= 20) - footer_height;
                let row = |y| {
                    (0..width)
                        .map(|x| frame.buffer.cell((x, y)).unwrap().symbol())
                        .collect::<String>()
                };
                if framed_footer {
                    assert_eq!(row(footer_top - 1).matches('╰').count(), 2);
                    assert_eq!(frame.buffer.cell((2, footer_top)).unwrap().symbol(), "╭");
                } else {
                    assert_eq!(row(footer_top - 2).matches('╰').count(), 2);
                    assert!(row(footer_top - 1).trim().is_empty());
                }
                assert!(row(footer_top + u16::from(framed_footer)).contains("/ Search"));
                let rendered: String = frame
                    .buffer
                    .content()
                    .iter()
                    .map(|cell| cell.symbol())
                    .collect();
                assert!(rendered.contains("staging"));
                assert!(rendered.contains("❯ staging"));
                assert!(frame.buffer.content().iter().any(|cell| {
                    cell.symbol() == "❯" && cell.fg == MOCHA.accent && cell.bg == MOCHA.surface
                }));
                let search_row = if height == 24 { 4 } else { 2 };
                let search_start = frame.buffer.cell((5, search_row)).unwrap();
                assert_eq!(search_start.symbol(), if framed_footer { "╭" } else { "/" });
                assert_eq!(search_start.fg, MOCHA.accent);
            }
        }
    }
}

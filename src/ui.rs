//! Вся отрисовка TUI. Модуль ничего не запускает и не меняет настройки:
//! он только читает `App` и складывает прямоугольники для мыши.

use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::models;
use crate::theme::Palette;
use crate::{format_duration, App, HitTarget, Hitbox, Item, LogKind, ServerPhase};

const MIN_WIDTH: u16 = 88;
const MIN_HEIGHT: u16 = 28;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let theme = app.theme;
    let area = frame.area();
    frame
        .buffer_mut()
        .set_style(area, Style::default().bg(theme.bg).fg(theme.text));

    let mut hits = Vec::with_capacity(24);
    app.log_area = Rect::default();

    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        draw_too_small(frame, area, &theme);
        app.hits = hits;
        return;
    }

    let outer = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(12),
        Constraint::Length(4),
    ])
    .split(area);

    draw_header(frame, outer[0], app, &mut hits, &theme);

    let left_width = ((area.width as u32 * 38) / 100).clamp(40, 56) as u16;
    let body =
        Layout::horizontal([Constraint::Length(left_width), Constraint::Min(44)]).split(outer[1]);

    draw_settings(frame, body[0], app, &mut hits, &theme);

    let right =
        Layout::vertical([Constraint::Percentage(62), Constraint::Percentage(38)]).split(body[1]);

    draw_monitor(frame, right[0], app, &mut hits, &theme);
    draw_logs(frame, right[1], app, &mut hits, &theme);
    draw_footer(frame, outer[2], app, &theme);
    if app.command_edit.is_some() {
        draw_command_editor(frame, area, app, &theme);
        app.hits.clear();
        return;
    }
    if app.suggestions_visible() {
        draw_suggestions(frame, area, app, &mut hits, &theme);
    }

    app.hits = hits;
}

fn panel(title: impl Into<String>, accent: Color, t: &Palette) -> Block<'static> {
    let title = title.into();
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.border))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(t.panel).fg(t.text))
}

fn draw_too_small(frame: &mut Frame, area: Rect, t: &Palette) {
    let message = format!(
        "Окно слишком маленькое\n\nНужно минимум {MIN_WIDTH} × {MIN_HEIGHT}.\nСейчас {} × {}.\n\nРазверни терминал на весь экран\nили уменьши шрифт (обычно Ctrl+-).\n\nCtrl+Q — выход.",
        area.width, area.height
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.orange))
        .title(Line::from(Span::styled(
            " llama.cpp · панель управления ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(t.panel).fg(t.text));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(
        Paragraph::new(message)
            .alignment(Alignment::Center)
            .style(Style::default().fg(t.text))
            .wrap(Wrap { trim: true }),
        inner,
    );
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App, hits: &mut Vec<Hitbox>, t: &Palette) {
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(area);

    frame
        .buffer_mut()
        .set_style(area, Style::default().bg(t.header_bg).fg(t.text));

    let top =
        Layout::horizontal([Constraint::Percentage(62), Constraint::Percentage(38)]).split(rows[0]);

    let brand = Line::from(vec![
        Span::styled(
            " llama.cpp",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  Панель управления", Style::default().fg(t.dim)),
    ]);
    frame.render_widget(
        Paragraph::new(brand).style(Style::default().bg(t.header_bg)),
        top[0],
    );

    let (status_color, status_text) = match app.phase {
        ServerPhase::Stopped => (t.dim, "Остановлен"),
        ServerPhase::Starting => (t.yellow, "Запускается"),
        ServerPhase::Running => (t.green, "Работает"),
        ServerPhase::Stopping => (t.orange, "Остановка"),
    };
    let mut status = vec![
        Span::styled(
            "● ",
            Style::default()
                .fg(status_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            status_text,
            Style::default()
                .fg(status_color)
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(pid) = app.pid {
        status.push(Span::styled(
            format!("  PID {pid}"),
            Style::default().fg(t.dim),
        ));
    }
    if let Some(uptime) = app.uptime() {
        status.push(Span::styled(
            format!("  {}", format_duration(uptime.as_secs())),
            Style::default().fg(t.dim),
        ));
    }
    frame.render_widget(
        Paragraph::new(Line::from(status))
            .alignment(Alignment::Right)
            .style(Style::default().bg(t.header_bg)),
        top[1],
    );

    let second =
        Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)]).split(rows[1]);

    let url_color = if app.phase == ServerPhase::Running {
        t.green
    } else {
        t.accent
    };
    let suffix = match app.phase {
        ServerPhase::Running | ServerPhase::Stopping => "  · сервер работает",
        _ => "  · после запуска",
    };
    let url_text = app.browser_url();
    let mut url_style = Style::default().fg(url_color).add_modifier(Modifier::BOLD);
    if app.hover == Some(HitTarget::OpenBrowser) {
        url_style = url_style.add_modifier(Modifier::UNDERLINED);
    }
    let url_prefix = " Открой: ";
    let url = Line::from(vec![
        Span::styled(url_prefix, Style::default().fg(t.dim)),
        Span::styled(url_text.clone(), url_style),
        Span::styled(suffix, Style::default().fg(t.dim)),
    ]);
    frame.render_widget(
        Paragraph::new(url).style(Style::default().bg(t.header_bg)),
        second[0],
    );
    // Ссылка в шапке кликабельна: считаем её позицию по длине префикса.
    let url_width = url_text.chars().count() as u16;
    let url_room = second[0]
        .width
        .saturating_sub(url_prefix.chars().count() as u16);
    if url_room > 0 {
        hits.push(Hitbox {
            rect: Rect {
                x: second[0].x + url_prefix.chars().count() as u16,
                y: second[0].y,
                width: url_width.min(url_room),
                height: 1,
            },
            target: HitTarget::OpenBrowser,
        });
    }

    if let Some(phone) = app.phone_url() {
        let phone_prefix = "Телефон: ";
        let total = phone_prefix.chars().count() + phone.chars().count();
        let mut phone_style = Style::default().fg(t.dim);
        if app.hover == Some(HitTarget::OpenPhone) {
            phone_style = Style::default()
                .fg(t.accent)
                .add_modifier(Modifier::UNDERLINED);
        }
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(phone_prefix, Style::default().fg(t.dim)),
                Span::styled(phone.clone(), phone_style),
            ]))
            .alignment(Alignment::Right)
            .style(Style::default().bg(t.header_bg)),
            second[1],
        );
        // Hitbox только если строка целиком помещается — иначе позиция уедет.
        if total <= second[1].width as usize {
            let width = phone.chars().count() as u16;
            hits.push(Hitbox {
                rect: Rect {
                    x: second[1].right().saturating_sub(width),
                    y: second[1].y,
                    width,
                    height: 1,
                },
                target: HitTarget::OpenPhone,
            });
        }
    } else {
        let network = match app.host.trim() {
            "" => "Адрес не задан".to_owned(),
            "0.0.0.0" | "::" => "Локальная сеть не определена".to_owned(),
            "127.0.0.1" | "localhost" | "::1" | "[::1]" => "Только этот компьютер".to_owned(),
            host => format!("Адрес: {host}"),
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                network,
                Style::default().fg(t.dim),
            )))
            .alignment(Alignment::Right)
            .style(Style::default().bg(t.header_bg)),
            second[1],
        );
    }

    for x in area.x..area.right() {
        frame.buffer_mut()[(x, rows[2].y)]
            .set_symbol("─")
            .set_style(Style::default().fg(t.border).bg(t.header_bg));
    }
}

fn draw_settings(frame: &mut Frame, area: Rect, app: &App, hits: &mut Vec<Hitbox>, t: &Palette) {
    let block = panel("Настройки", t.accent, t);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 10 {
        return;
    }

    let rows = Layout::vertical([
        Constraint::Length(1), // подпись пути
        Constraint::Length(1), // поле пути
        Constraint::Length(1), // отступ
        Constraint::Length(5), // числовые параметры
        Constraint::Length(1), // отступ
        Constraint::Length(1), // подпись host
        Constraint::Length(1), // поле host
        Constraint::Length(1), // отступ
        Constraint::Length(2), // чекбоксы
        Constraint::Length(1), // доступ с телефона
        Constraint::Length(1), // кнопки
        Constraint::Length(1), // подсказка кнопок
        Constraint::Min(0),
    ])
    .flex(Flex::Start)
    .split(inner);

    let buf = frame.buffer_mut();

    draw_section_label(buf, rows[0], "Файл модели (.gguf)", t);
    draw_text_input(
        buf,
        rows[1],
        &app.model_path,
        app.path_cursor,
        app.focused() == Item::Path,
        app.hover == Some(HitTarget::Path),
        "начни вводить имя модели — найдётся .gguf",
        HitTarget::Path,
        hits,
        t,
    );

    // Numeric rows are laid out separately, чтобы высота была ровно 5 строк.
    let number_rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(rows[3]);

    draw_number_row(
        buf,
        number_rows[0],
        app,
        Item::Ngl,
        "Слои GPU (-ngl)",
        &app.ngl.to_string(),
        HitTarget::Ngl,
        HitTarget::NglMinus,
        HitTarget::NglPlus,
        hits,
        t,
    );
    draw_number_row(
        buf,
        number_rows[1],
        app,
        Item::NCpuMoe,
        "Эксперты MoE",
        &app.n_cpu_moe.to_string(),
        HitTarget::NCpuMoe,
        HitTarget::NCpuMoeMinus,
        HitTarget::NCpuMoePlus,
        hits,
        t,
    );
    draw_number_row(
        buf,
        number_rows[2],
        app,
        Item::Ctx,
        "Контекст (-c)",
        &app.context.to_string(),
        HitTarget::Ctx,
        HitTarget::CtxMinus,
        HitTarget::CtxPlus,
        hits,
        t,
    );
    draw_number_row(
        buf,
        number_rows[3],
        app,
        Item::Threads,
        "Потоки (-t)",
        &app.threads.to_string(),
        HitTarget::Threads,
        HitTarget::ThreadsMinus,
        HitTarget::ThreadsPlus,
        hits,
        t,
    );
    // Пятая строка — порт: он относится к сети, но живёт рядом с остальными числами.
    draw_number_row(
        buf,
        number_rows[4],
        app,
        Item::Port,
        "Порт (--port)",
        &app.port.to_string(),
        HitTarget::Port,
        HitTarget::PortMinus,
        HitTarget::PortPlus,
        hits,
        t,
    );

    draw_section_label(buf, rows[5], "Адрес сервера (--host)", t);
    draw_text_input(
        buf,
        rows[6],
        &app.host,
        app.host_cursor,
        app.focused() == Item::Host,
        app.hover == Some(HitTarget::Host),
        "0.0.0.0 — доступ с телефона, 127.0.0.1 — только этот ПК",
        HitTarget::Host,
        hits,
        t,
    );

    let checkbox_rows =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(rows[8]);
    draw_checkbox(
        buf,
        checkbox_rows[0],
        app,
        Item::Flash,
        app.flash_attn,
        "Flash Attention (-fa)",
        HitTarget::Flash,
        hits,
        t,
    );
    draw_checkbox(
        buf,
        checkbox_rows[1],
        app,
        Item::NoReasoning,
        app.no_reasoning,
        "Без режима раздумий",
        HitTarget::NoReasoning,
        hits,
        t,
    );
    draw_checkbox(
        buf,
        rows[9],
        app,
        Item::Network,
        app.network_open(),
        "Доступ с телефона",
        HitTarget::Network,
        hits,
        t,
    );

    let button_area = rows[10];
    let gap = 1;
    let button_width = button_area.width.saturating_sub(gap) / 2;
    let start_rect = Rect {
        x: button_area.x,
        y: button_area.y,
        width: button_width,
        height: 1,
    };
    let stop_rect = Rect {
        x: button_area.x + button_width + gap,
        y: button_area.y,
        width: button_area.width.saturating_sub(button_width + gap),
        height: 1,
    };

    draw_button(
        buf,
        start_rect,
        "[ ▶ Запустить ]",
        app.phase == ServerPhase::Stopped,
        app.hover == Some(HitTarget::Start),
        app.focused() == Item::Start,
        t.green,
        HitTarget::Start,
        hits,
        t,
    );
    draw_button(
        buf,
        stop_rect,
        "[ ■ Остановить ]",
        app.phase != ServerPhase::Stopped,
        app.hover == Some(HitTarget::Stop),
        app.focused() == Item::Stop,
        t.red,
        HitTarget::Stop,
        hits,
        t,
    );

    let hint = Line::from(vec![
        Span::styled(" F5", Style::default().fg(t.accent)),
        Span::styled(" — запуск   ", Style::default().fg(t.dim)),
        Span::styled("F6", Style::default().fg(t.accent)),
        Span::styled(" — остановка", Style::default().fg(t.dim)),
    ]);
    frame.render_widget(
        Paragraph::new(hint)
            .alignment(Alignment::Center)
            .style(Style::default().bg(t.panel)),
        rows[11],
    );

    if rows[12].height > 0 {
        draw_settings_extra(frame, rows[12], app, hits, t);
    }
}

fn draw_settings_extra(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    hits: &mut Vec<Hitbox>,
    t: &Palette,
) {
    let (note, color) = if app.phase != ServerPhase::Stopped {
        ("Сервер работает.\nИзменения — после перезапуска.", t.green)
    } else if !app.server_found {
        ("llama.cpp не найден.\nЗадай LLAMA_SERVER_BIN.", t.yellow)
    } else {
        (
            "Совет: наведи мышь на параметр —\nвнизу появится объяснение.",
            t.dim,
        )
    };

    if area.height == 0 || area.width == 0 {
        return;
    }

    // В тесном окне оставляем одну строку под команду, чтобы до неё можно
    // было добраться мышью даже без места для предпросмотра.
    let compact = area.height < 5;
    let command_height = if compact { 1 } else { area.height - 3 };
    let note_height = area.height.saturating_sub(command_height);

    if note_height > 0 {
        frame.render_widget(
            Paragraph::new(note)
                .style(Style::default().bg(t.panel).fg(color))
                .wrap(Wrap { trim: true }),
            Rect {
                x: area.x,
                y: area.y,
                width: area.width,
                height: note_height.min(2),
            },
        );
    }

    let focused = app.focused() == Item::Command;
    let hovered = app.hover == Some(HitTarget::Command);
    let background = if focused {
        t.focus_bg
    } else if hovered {
        t.panel_hover
    } else {
        t.panel
    };
    let state = if app.command_override.is_some() {
        "своя"
    } else {
        "авто"
    };
    let command_area = Rect {
        x: area.x,
        y: area.y + note_height,
        width: area.width,
        height: command_height,
    };

    if compact {
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!(
                    "{} Команда · {state} · F8 — править",
                    if focused { "›" } else { " " }
                ),
                Style::default()
                    .fg(if focused { t.accent } else { t.dim })
                    .bg(background)
                    .add_modifier(Modifier::BOLD),
            ))
            .style(Style::default().bg(background)),
            command_area,
        );
    } else {
        let title_area = Rect {
            height: 1,
            ..command_area
        };
        frame.render_widget(
            Paragraph::new(Span::styled(
                if focused {
                    format!("› Команда запуска · F8 · {state}")
                } else {
                    "  Команда запуска · F8 — править".to_owned()
                },
                Style::default()
                    .fg(if focused { t.accent } else { t.dim })
                    .bg(background)
                    .add_modifier(Modifier::BOLD),
            ))
            .style(Style::default().bg(background)),
            title_area,
        );

        let preview_area = Rect {
            y: command_area.y + 1,
            height: command_area.height.saturating_sub(1),
            ..command_area
        };
        if preview_area.height > 0 {
            frame.render_widget(
                Paragraph::new(format!(" {}", app.command_preview()))
                    .style(
                        Style::default()
                            .bg(background)
                            .fg(if focused { t.text } else { t.dim }),
                    )
                    .wrap(Wrap { trim: true }),
                preview_area,
            );
        }
    }

    hits.push(Hitbox {
        rect: command_area,
        target: HitTarget::Command,
    });
}

fn draw_section_label(buf: &mut Buffer, area: Rect, text: &str, t: &Palette) {
    buf.set_style(area, Style::default().bg(t.panel));
    if text.is_empty() || area.width == 0 {
        return;
    }
    buf.set_stringn(
        area.x,
        area.y,
        format!(" {text}"),
        area.width as usize,
        Style::default().fg(t.dim).add_modifier(Modifier::BOLD),
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_text_input(
    buf: &mut Buffer,
    area: Rect,
    text: &str,
    cursor: usize,
    focused: bool,
    hovered: bool,
    placeholder: &str,
    target: HitTarget,
    hits: &mut Vec<Hitbox>,
    t: &Palette,
) {
    let background = if focused {
        t.focus_bg
    } else if hovered {
        t.panel_hover
    } else {
        t.panel_alt
    };
    buf.set_style(area, Style::default().bg(background).fg(t.text));
    if area.width < 4 {
        return;
    }

    let marker = if focused { "›" } else { " " };
    buf.set_string(
        area.x,
        area.y,
        marker,
        Style::default()
            .bg(background)
            .fg(t.accent)
            .add_modifier(Modifier::BOLD),
    );

    let available = area.width.saturating_sub(3) as usize;
    let length = text.chars().count();
    let cursor = cursor.min(length);
    let start = if available == 0 {
        0
    } else if cursor >= available {
        cursor - available + 1
    } else {
        0
    };

    let input_x = area.x + 2;
    if text.is_empty() && !focused {
        buf.set_stringn(
            input_x,
            area.y,
            placeholder,
            available,
            Style::default().bg(background).fg(t.dim),
        );
    } else {
        let visible: String = text.chars().skip(start).take(available).collect();
        let text_style = if focused {
            Style::default()
                .bg(background)
                .fg(t.text)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(background).fg(t.text)
        };
        buf.set_stringn(input_x, area.y, visible, available, text_style);
        if focused {
            let cursor_x = input_x + (cursor.saturating_sub(start)) as u16;
            if cursor_x < area.right() {
                buf[(cursor_x, area.y)].set_symbol(" ").set_style(
                    Style::default()
                        .bg(t.accent)
                        .fg(t.bg)
                        .add_modifier(Modifier::BOLD),
                );
                // Если под курсором был символ, возвращаем его обратно.
                if let Some(ch) = text.chars().nth(cursor) {
                    buf[(cursor_x, area.y)].set_symbol(ch.to_string().as_str());
                }
            }
        }
    }

    hits.push(Hitbox { rect: area, target });
}

#[allow(clippy::too_many_arguments)]
fn draw_number_row(
    buf: &mut Buffer,
    area: Rect,
    app: &App,
    item: Item,
    label: &str,
    value: &str,
    row_target: HitTarget,
    minus_target: HitTarget,
    plus_target: HitTarget,
    hits: &mut Vec<Hitbox>,
    t: &Palette,
) {
    let focused = app.focused() == item;
    let background = if focused { t.focus_bg } else { t.panel };
    buf.set_style(area, Style::default().bg(background));

    // Строка добавляется первой, чтобы [+] и [-] имели приоритет при клике.
    hits.push(Hitbox {
        rect: area,
        target: row_target,
    });

    let chunks = Layout::horizontal([
        Constraint::Length(2),
        Constraint::Min(8),
        Constraint::Length(7),
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Length(3),
    ])
    .split(area);

    buf.set_string(
        chunks[0].x,
        area.y,
        if focused { "▸" } else { " " },
        Style::default()
            .bg(background)
            .fg(t.accent)
            .add_modifier(Modifier::BOLD),
    );
    let label_style = Style::default()
        .bg(background)
        .fg(if focused { t.text } else { t.dim });
    let label_style = if focused {
        label_style.add_modifier(Modifier::BOLD)
    } else {
        label_style
    };
    buf.set_stringn(
        chunks[1].x,
        area.y,
        label,
        chunks[1].width as usize,
        label_style,
    );

    let value_width = value.chars().count() as u16;
    let value_x = chunks[2].x + chunks[2].width.saturating_sub(value_width + 1);
    buf.set_string(
        value_x,
        area.y,
        value,
        Style::default()
            .bg(background)
            .fg(if focused { t.accent } else { t.text })
            .add_modifier(Modifier::BOLD),
    );

    draw_step_button(
        buf,
        chunks[3],
        "[-]",
        app.hover == Some(minus_target),
        focused,
        minus_target,
        hits,
        t,
    );
    draw_step_button(
        buf,
        chunks[5],
        "[+]",
        app.hover == Some(plus_target),
        focused,
        plus_target,
        hits,
        t,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_step_button(
    buf: &mut Buffer,
    area: Rect,
    text: &str,
    hovered: bool,
    focused: bool,
    target: HitTarget,
    hits: &mut Vec<Hitbox>,
    t: &Palette,
) {
    let style = if hovered {
        Style::default()
            .bg(t.accent)
            .fg(t.bg)
            .add_modifier(Modifier::BOLD)
    } else if focused {
        Style::default()
            .bg(t.focus_bg)
            .fg(t.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().bg(t.panel).fg(t.dim)
    };
    buf.set_style(area, style);
    buf.set_stringn(area.x, area.y, text, area.width as usize, style);
    hits.push(Hitbox { rect: area, target });
}

#[allow(clippy::too_many_arguments)]
fn draw_checkbox(
    buf: &mut Buffer,
    area: Rect,
    app: &App,
    item: Item,
    checked: bool,
    label: &str,
    target: HitTarget,
    hits: &mut Vec<Hitbox>,
    t: &Palette,
) {
    let focused = app.focused() == item;
    let hovered = app.hover == Some(target);
    let background = if focused {
        t.focus_bg
    } else if hovered {
        t.panel_hover
    } else {
        t.panel
    };
    buf.set_style(area, Style::default().bg(background));
    if area.width < 8 {
        return;
    }

    buf.set_string(
        area.x,
        area.y,
        if focused { "▸ " } else { "  " },
        Style::default()
            .bg(background)
            .fg(t.accent)
            .add_modifier(Modifier::BOLD),
    );
    buf.set_string(
        area.x + 2,
        area.y,
        if checked { "[x]" } else { "[ ]" },
        Style::default()
            .bg(background)
            .fg(if checked { t.green } else { t.dim })
            .add_modifier(Modifier::BOLD),
    );
    let label_style = Style::default().bg(background).fg(t.text);
    let label_style = if focused {
        label_style.add_modifier(Modifier::BOLD)
    } else {
        label_style
    };
    buf.set_stringn(
        area.x + 6,
        area.y,
        label,
        area.width.saturating_sub(6) as usize,
        label_style,
    );

    hits.push(Hitbox { rect: area, target });
}

#[allow(clippy::too_many_arguments)]
fn draw_button(
    buf: &mut Buffer,
    area: Rect,
    text: &str,
    enabled: bool,
    hovered: bool,
    focused: bool,
    color: Color,
    target: HitTarget,
    hits: &mut Vec<Hitbox>,
    t: &Palette,
) {
    let background = if !enabled {
        t.panel_alt
    } else if hovered {
        color
    } else if focused {
        t.focus_bg
    } else {
        t.panel_alt
    };
    let foreground = if !enabled {
        t.dim
    } else if hovered {
        t.bg
    } else {
        color
    };
    let style = Style::default()
        .bg(background)
        .fg(foreground)
        .add_modifier(Modifier::BOLD);
    buf.set_style(area, style);

    let width = text.chars().count() as u16;
    let x = area.x + area.width.saturating_sub(width) / 2;
    buf.set_stringn(x, area.y, text, area.width as usize, style);
    hits.push(Hitbox { rect: area, target });
}

fn draw_monitor(frame: &mut Frame, area: Rect, app: &App, hits: &mut Vec<Hitbox>, t: &Palette) {
    let block = panel("Мониторинг · 1 с", t.accent, t);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width < 20 {
        return;
    }

    let buf = frame.buffer_mut();
    buf.set_style(inner, Style::default().bg(t.panel));
    let bottom = inner.bottom();
    let mut y = inner.y;

    let (cpu_pct, cpu_count) = app
        .metrics
        .as_ref()
        .map(|metrics| (metrics.cpu_percent, metrics.cpu_count))
        .unwrap_or((0.0, 0));
    let cpu_label = if cpu_count > 0 {
        format!("CPU/{cpu_count}")
    } else {
        "CPU".to_owned()
    };

    let graph_cpu = if inner.height >= 12 { 2 } else { 1 };
    let graph_vram = if inner.height >= 13 { 2 } else { 1 };
    let spacer_cpu = inner.height >= 14;
    let spacer_gpu = inner.height >= 15;

    draw_metric(
        buf,
        row(inner, y),
        &cpu_label,
        cpu_pct,
        &format!("{cpu_pct:>3.0}%"),
        MetricKind::Cpu,
        HitTarget::Cpu,
        hits,
        t,
    );
    y += 1;
    if y < bottom {
        let height = graph_cpu.min(bottom - y);
        let rect = block_rect(inner.x, y, inner.width, height);
        draw_history(buf, rect, &app.hist_cpu, 100.0, MetricKind::Cpu, t);
        hits.push(Hitbox {
            rect,
            target: HitTarget::Cpu,
        });
        y += height;
    }

    if spacer_cpu && y < bottom {
        y += 1;
    }

    let (ram_used, ram_total) = app
        .metrics
        .as_ref()
        .map(|metrics| (metrics.ram_used, metrics.ram_total))
        .unwrap_or((0, 0));
    let ram_pct = percent(ram_used, ram_total);
    let ram_value = format!(
        "{:.1}/{:.1} ГБ {:>3.0}%",
        gib(ram_used),
        gib(ram_total),
        ram_pct
    );
    if y < bottom {
        draw_metric(
            buf,
            row(inner, y),
            "RAM",
            ram_pct,
            &ram_value,
            MetricKind::Ram,
            HitTarget::Ram,
            hits,
            t,
        );
        y += 1;
    }
    if y < bottom {
        let rect = row(inner, y);
        draw_history(buf, rect, &app.hist_ram, 100.0, MetricKind::Ram, t);
        hits.push(Hitbox {
            rect,
            target: HitTarget::Ram,
        });
        y += 1;
    }

    let (swap_used, swap_total) = app
        .metrics
        .as_ref()
        .map(|metrics| (metrics.swap_used, metrics.swap_total))
        .unwrap_or((0, 0));
    let swap_pct = percent(swap_used, swap_total);
    let swap_value = format!(
        "{:.1}/{:.1} ГБ {:>3.0}%",
        gib(swap_used),
        gib(swap_total),
        swap_pct
    );
    if y < bottom {
        draw_metric(
            buf,
            row(inner, y),
            "SWAP",
            swap_pct,
            &swap_value,
            MetricKind::Swap,
            HitTarget::Swap,
            hits,
            t,
        );
        y += 1;
    }
    if y < bottom {
        let rect = row(inner, y);
        draw_history(buf, rect, &app.hist_swap, 100.0, MetricKind::Swap, t);
        hits.push(Hitbox {
            rect,
            target: HitTarget::Swap,
        });
        y += 1;
    }

    if spacer_gpu && y < bottom {
        y += 1;
    }

    let gpu = app
        .metrics
        .as_ref()
        .and_then(|metrics| metrics.gpu.as_ref());
    match gpu {
        Some(gpu) => {
            if y < bottom {
                let rect = row(inner, y);
                draw_gpu_header(
                    buf,
                    rect,
                    &gpu.name,
                    gpu.temperature_c,
                    gpu.utilization_pct,
                    t,
                );
                hits.push(Hitbox {
                    rect,
                    target: HitTarget::Gpu,
                });
                y += 1;
            }

            let vram_pct = percent(gpu.vram_used, gpu.vram_total);
            let vram_value = format!(
                "{:.1}/{:.1} ГБ {:>3.0}%",
                gib(gpu.vram_used),
                gib(gpu.vram_total),
                vram_pct
            );
            if y < bottom {
                draw_metric(
                    buf,
                    row(inner, y),
                    "VRAM",
                    vram_pct,
                    &vram_value,
                    MetricKind::Vram,
                    HitTarget::Vram,
                    hits,
                    t,
                );
                y += 1;
            }
            if y < bottom {
                let height = graph_vram.min(bottom - y);
                let rect = block_rect(inner.x, y, inner.width, height);
                draw_history(buf, rect, &app.hist_vram, 100.0, MetricKind::Vram, t);
                hits.push(Hitbox {
                    rect,
                    target: HitTarget::Vram,
                });
                y += height;
            }
            if y < bottom {
                draw_metric(
                    buf,
                    row(inner, y),
                    "TEMP",
                    gpu.temperature_c as f32,
                    &format!("{:>3}°C", gpu.temperature_c),
                    MetricKind::Temp,
                    HitTarget::Temp,
                    hits,
                    t,
                );
                y += 1;
            }
            if y < bottom {
                let rect = row(inner, y);
                draw_history(buf, rect, &app.hist_temp, 100.0, MetricKind::Temp, t);
                hits.push(Hitbox {
                    rect,
                    target: HitTarget::Temp,
                });
            }
        }
        None => {
            if y < bottom {
                let rect = row(inner, y);
                draw_gpu_missing(buf, rect, t);
                hits.push(Hitbox {
                    rect,
                    target: HitTarget::Gpu,
                });
                y += 1;
            }
            if y < bottom {
                let rect = row(inner, y);
                let message = app
                    .metrics
                    .as_ref()
                    .and_then(|metrics| metrics.gpu_error.as_deref())
                    .unwrap_or("NVML ещё не ответил. Подожди секунду…");
                buf.set_stringn(
                    inner.x + 1,
                    y,
                    message,
                    inner.width.saturating_sub(2) as usize,
                    Style::default().bg(t.panel).fg(t.yellow),
                );
                hits.push(Hitbox {
                    rect,
                    target: HitTarget::Gpu,
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_metric(
    buf: &mut Buffer,
    area: Rect,
    label: &str,
    percent: f32,
    value: &str,
    kind: MetricKind,
    target: HitTarget,
    hits: &mut Vec<Hitbox>,
    t: &Palette,
) {
    buf.set_style(area, Style::default().bg(t.panel));
    hits.push(Hitbox { rect: area, target });
    if area.width < 18 {
        return;
    }

    let label_width = 9.min(area.width);
    let value_width =
        (value.chars().count() as u16).min(area.width.saturating_sub(label_width + 4));
    let bar_width = 10.min(area.width.saturating_sub(label_width + value_width + 3));

    buf.set_stringn(
        area.x,
        area.y,
        label,
        label_width as usize,
        Style::default()
            .bg(t.panel)
            .fg(kind.color(percent, t))
            .add_modifier(Modifier::BOLD),
    );

    let bar_start = area.x + label_width + 1;
    if bar_width > 0 {
        let filled =
            ((bar_width as f32 * percent.clamp(0.0, 100.0) / 100.0).round() as u16).min(bar_width);
        let color = kind.color(percent, t);
        for index in 0..bar_width {
            let (symbol, foreground) = if index < filled {
                ("█", color)
            } else {
                ("░", t.border)
            };
            buf[(bar_start + index, area.y)]
                .set_symbol(symbol)
                .set_style(Style::default().bg(t.panel).fg(foreground));
        }
    }

    let value_x = area.right().saturating_sub(value_width);
    buf.set_stringn(
        value_x,
        area.y,
        value,
        value_width as usize,
        Style::default()
            .bg(t.panel)
            .fg(if kind == MetricKind::Temp {
                kind.color(percent, t)
            } else {
                t.text
            }),
    );
}

fn draw_history(
    buf: &mut Buffer,
    area: Rect,
    history: &std::collections::VecDeque<f32>,
    max: f32,
    kind: MetricKind,
    t: &Palette,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    buf.set_style(area, Style::default().bg(t.panel));

    // Тихая линия-основание: график читается как шкала даже до накопления
    // истории, а не как одинокий символ у правого края.
    let baseline_y = area.y + area.height - 1;
    for x in 0..area.width {
        buf[(area.x + x, baseline_y)].set_symbol("·").set_style(
            Style::default()
                .bg(t.panel)
                .fg(t.border)
                .add_modifier(Modifier::DIM),
        );
    }

    let sample_count = history.len().min(area.width as usize);
    let offset = area.width as usize - sample_count;
    let units_per_column = area.height as u32 * 8;

    for x in 0..area.width {
        let index = x as usize;
        if index < offset {
            continue;
        }
        let value = history
            .get(history.len().saturating_sub(sample_count) + index - offset)
            .copied()
            .unwrap_or(0.0)
            .clamp(0.0, max);
        let ratio = if max > 0.0 { value / max } else { 0.0 };
        let mut total_units = (ratio * units_per_column as f32).round() as u32;
        if ratio > 0.0 && total_units == 0 {
            total_units = 1;
        }
        let color = kind.color(value, t);

        for row_index in 0..area.height {
            let from_bottom = area.height - 1 - row_index;
            let units = total_units.saturating_sub(from_bottom as u32 * 8).min(8) as usize;
            let symbol = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"][units];
            if units > 0 {
                buf[(area.x + x, area.y + row_index)]
                    .set_symbol(symbol)
                    .set_style(Style::default().bg(t.panel).fg(color));
            }
        }
    }
}

fn draw_gpu_header(
    buf: &mut Buffer,
    area: Rect,
    name: &str,
    temperature: u32,
    utilization: u32,
    t: &Palette,
) {
    buf.set_style(area, Style::default().bg(t.panel));
    let right = format!("{temperature}°C · {utilization}%");
    let right_width = right.chars().count() as u16;
    let name_width = area.width.saturating_sub(5 + right_width + 1);

    buf.set_string(
        area.x,
        area.y,
        " GPU ",
        Style::default()
            .bg(t.panel)
            .fg(t.accent)
            .add_modifier(Modifier::BOLD),
    );
    if name_width > 0 {
        buf.set_stringn(
            area.x + 5,
            area.y,
            name,
            name_width as usize,
            Style::default().bg(t.panel).fg(t.text),
        );
    }
    let right_x = area.right().saturating_sub(right_width);
    buf.set_stringn(
        right_x,
        area.y,
        right,
        right_width as usize,
        Style::default()
            .bg(t.panel)
            .fg(MetricKind::Temp.color(temperature as f32, t))
            .add_modifier(Modifier::BOLD),
    );
}

fn draw_gpu_missing(buf: &mut Buffer, area: Rect, t: &Palette) {
    buf.set_style(area, Style::default().bg(t.panel));
    buf.set_stringn(
        area.x,
        area.y,
        " GPU · NVML недоступен",
        area.width as usize,
        Style::default()
            .bg(t.panel)
            .fg(t.yellow)
            .add_modifier(Modifier::BOLD),
    );
}

fn draw_logs(frame: &mut Frame, area: Rect, app: &mut App, hits: &mut Vec<Hitbox>, t: &Palette) {
    app.log_area = area;
    let base_block = panel("Логи", t.accent, t);
    let inner = base_block.inner(area);
    if inner.height == 0 || inner.width == 0 {
        frame.render_widget(base_block, area);
        return;
    }

    let width = inner.width.max(1) as usize;
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(app.logs.len() + 8);

    for log in &app.logs {
        let (marker, style) = log_marker(log.kind, t);
        let decorated = format!("{marker}{}", log.text);
        for chunk in wrap_text(&decorated, width) {
            lines.push(Line::from(Span::styled(chunk, style)));
        }
    }

    let viewport = inner.height as usize;
    let max_scroll = lines.len().saturating_sub(viewport);
    let scroll = app.log_scroll.min(max_scroll);
    app.log_scroll = scroll;

    let title = if scroll == 0 {
        "Логи llama-server · авто".to_owned()
    } else {
        format!("Логи · прокрутка ↑{scroll} · PgDn")
    };
    let accent = if app.phase == ServerPhase::Running {
        t.green
    } else {
        t.accent
    };
    let block = panel(title, accent, t);
    frame.render_widget(block, area);

    let copy_label = " F7 копировать ";
    let copy_width = copy_label.chars().count() as u16;
    if area.width > copy_width + 12 {
        let copy_x = area.right() - copy_width - 1;
        let hovered = app.hover == Some(HitTarget::CopyLogs);
        let copy_background = if hovered { t.panel_hover } else { t.panel };
        frame.buffer_mut().set_stringn(
            copy_x,
            area.y,
            copy_label,
            copy_width as usize,
            Style::default()
                .fg(if hovered { t.accent } else { t.dim })
                .bg(copy_background)
                .add_modifier(if hovered {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        );
        hits.push(Hitbox {
            rect: Rect {
                x: copy_x,
                y: area.y,
                width: copy_width,
                height: 1,
            },
            target: HitTarget::CopyLogs,
        });
    }

    if lines.is_empty() {
        frame.render_widget(
            Paragraph::new(
                "Логи появятся здесь.\nУкажи .gguf слева и нажми F5 — программа покажет всё, что сообщает llama-server.",
            )
            .alignment(Alignment::Center)
            .style(Style::default().fg(t.dim))
            .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    }

    let start = lines.len().saturating_sub(viewport + scroll);
    let visible: Vec<Line<'static>> = lines.into_iter().skip(start).take(viewport).collect();
    frame.render_widget(
        Paragraph::new(visible).style(Style::default().bg(t.panel).fg(t.text)),
        inner,
    );
}

fn draw_command_editor(frame: &mut Frame, area: Rect, app: &App, t: &Palette) {
    let Some(edit) = &app.command_edit else {
        return;
    };

    let width = area.width.saturating_sub(8).clamp(44, 110);
    let height = 9.min(area.height.saturating_sub(2)).max(7);
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.accent))
        .title(Line::from(Span::styled(
            " Команда запуска ",
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(t.panel).fg(t.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height == 0 || inner.width < 10 {
        return;
    }

    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);

    let buf = frame.buffer_mut();
    buf.set_stringn(
        rows[0].x,
        rows[0].y,
        " Полная команда целиком; запускается через sh -c.",
        rows[0].width as usize,
        Style::default().fg(t.dim),
    );

    let input_area = rows[2];
    buf.set_style(input_area, Style::default().bg(t.panel_alt).fg(t.text));
    buf.set_string(
        input_area.x,
        input_area.y,
        "›",
        Style::default()
            .bg(t.panel_alt)
            .fg(t.accent)
            .add_modifier(Modifier::BOLD),
    );

    let available = input_area.width.saturating_sub(3) as usize;
    let length = edit.chars().count();
    let cursor = app.command_cursor.min(length);
    let start = if available == 0 {
        0
    } else if cursor >= available {
        cursor - available + 1
    } else {
        0
    };
    let visible: String = edit.chars().skip(start).take(available).collect();
    buf.set_stringn(
        input_area.x + 2,
        input_area.y,
        visible,
        available,
        Style::default().bg(t.panel_alt).fg(t.text),
    );

    if available > 0 {
        let cursor_x = input_area.x + 2 + (cursor.saturating_sub(start)) as u16;
        if cursor_x < input_area.right() {
            let symbol = edit.chars().nth(cursor).map(|ch| ch.to_string());
            buf[(cursor_x, input_area.y)].set_symbol(symbol.as_deref().unwrap_or(" "));
            buf[(cursor_x, input_area.y)].set_style(
                Style::default()
                    .bg(t.accent)
                    .fg(t.bg)
                    .add_modifier(Modifier::BOLD),
            );
        }
    }

    buf.set_stringn(
        rows[4].x,
        rows[4].y,
        " Enter — сохранить · Esc — отмена · Ctrl+U — очистить и вернуть автосборку",
        rows[4].width as usize,
        Style::default().fg(t.dim),
    );
    buf.set_stringn(
        rows[5].x,
        rows[5].y,
        " Кавычки и пайпы работают как в терминале.",
        rows[5].width as usize,
        Style::default().fg(t.dim),
    );
}

fn draw_footer(frame: &mut Frame, area: Rect, app: &App, t: &Palette) {
    let rows = Layout::vertical([Constraint::Length(2), Constraint::Length(2)]).split(area);

    let tooltip = app
        .hover
        .map(HitTarget::tooltip)
        .unwrap_or_else(|| app.focused().tooltip());
    let prefix = if app.hover.is_some() { "? " } else { "▸ " };
    let tooltip = Line::from(vec![
        Span::styled(
            prefix,
            Style::default()
                .fg(t.accent)
                .bg(t.panel_alt)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(tooltip, Style::default().fg(t.text).bg(t.panel_alt)),
    ]);
    frame.render_widget(
        Paragraph::new(tooltip)
            .style(Style::default().bg(t.panel_alt))
            .wrap(Wrap { trim: true }),
        rows[0],
    );

    let help = if app.suggestions_visible() && !app.suggestions.is_empty() {
        Line::from(vec![
            Span::styled("↑/↓", Style::default().fg(t.accent)),
            Span::styled(" — выбор · ", Style::default().fg(t.dim)),
            Span::styled("Enter", Style::default().fg(t.accent)),
            Span::styled(" — подставить · ", Style::default().fg(t.dim)),
            Span::styled("Esc", Style::default().fg(t.accent)),
            Span::styled(" — закрыть · ", Style::default().fg(t.dim)),
            Span::styled("Tab", Style::default().fg(t.accent)),
            Span::styled(" — дальше", Style::default().fg(t.dim)),
        ])
    } else {
        Line::from(vec![
            Span::styled("Tab/↑↓", Style::default().fg(t.accent)),
            Span::styled(" — выбор · ", Style::default().fg(t.dim)),
            Span::styled("←/→", Style::default().fg(t.accent)),
            Span::styled(" — изменить · ", Style::default().fg(t.dim)),
            Span::styled("Space", Style::default().fg(t.accent)),
            Span::styled(" — вкл · ", Style::default().fg(t.dim)),
            Span::styled("F5", Style::default().fg(t.green)),
            Span::styled(" — запуск · ", Style::default().fg(t.dim)),
            Span::styled("F6", Style::default().fg(t.red)),
            Span::styled(" — стоп · ", Style::default().fg(t.dim)),
            Span::styled("F7", Style::default().fg(t.accent)),
            Span::styled(" — логи · ", Style::default().fg(t.dim)),
            Span::styled("F8", Style::default().fg(t.accent)),
            Span::styled(" — команда · ", Style::default().fg(t.dim)),
            Span::styled("Ctrl+Q", Style::default().fg(t.accent)),
            Span::styled(" — выход", Style::default().fg(t.dim)),
        ])
    };
    frame.render_widget(
        Paragraph::new(help)
            .style(Style::default().bg(t.bg))
            .wrap(Wrap { trim: true }),
        rows[1],
    );
}

fn draw_suggestions(frame: &mut Frame, area: Rect, app: &App, hits: &mut Vec<Hitbox>, t: &Palette) {
    let Some(input) = hits
        .iter()
        .find(|hitbox| hitbox.target == HitTarget::Path)
        .map(|hitbox| hitbox.rect)
    else {
        return;
    };

    let below = area.bottom().saturating_sub(input.bottom() + 1) as usize;
    if below < 3 {
        return;
    }
    let max_rows = (below - 2).min(8);
    let count = app.suggestions.len();
    let visible = count.min(max_rows);
    let rect = Rect {
        x: input.x,
        y: input.y + 1,
        width: input.width.min(area.right().saturating_sub(input.x)),
        height: (visible.max(1) + 2) as u16,
    };

    let title = if count > 0 {
        format!(" Модели · {count} ")
    } else if app.model_index_loading() {
        " Поиск моделей… ".to_owned()
    } else {
        " Модели ".to_owned()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(t.accent))
        .title(Line::from(Span::styled(
            title,
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(t.panel).fg(t.text));

    frame.render_widget(Clear, rect);
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height == 0 || inner.width < 8 {
        return;
    }

    if count == 0 {
        let message = if app.model_index_loading() {
            "Ищу .gguf в домашнем каталоге…"
        } else {
            "Ничего не найдено. Вставь путь."
        };
        frame.render_widget(
            Paragraph::new(Span::styled(
                message,
                Style::default().fg(t.dim).bg(t.panel),
            )),
            inner,
        );
        return;
    }

    let start = if count <= visible {
        0
    } else {
        app.suggestion_index
            .saturating_sub(visible.saturating_sub(1))
            .min(count - visible)
    };

    let marker_width = 2u16;
    let gap = 2u16;
    let available = inner.width.saturating_sub(marker_width + gap);
    let longest_name = app
        .suggestions
        .iter()
        .skip(start)
        .take(visible)
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().chars().count())
        .max()
        .unwrap_or(0);
    let dir_min = (available / 3).min(10);
    let name_width = (longest_name as u16)
        .saturating_add(1)
        .max(8)
        .min(available.saturating_sub(dir_min));
    let dir_width = available.saturating_sub(name_width);

    let buf = frame.buffer_mut();
    for (offset, path) in app.suggestions.iter().skip(start).take(visible).enumerate() {
        let index = start + offset;
        let y = inner.y + offset as u16;
        let selected = index == app.suggestion_index;
        let background = if selected { t.focus_bg } else { t.panel };

        for x in inner.x..inner.right() {
            buf[(x, y)]
                .set_symbol(" ")
                .set_style(Style::default().bg(background));
        }

        let marker = if selected { "▸ " } else { "  " };
        buf.set_stringn(
            inner.x,
            y,
            marker,
            marker_width as usize,
            Style::default()
                .bg(background)
                .fg(t.accent)
                .add_modifier(Modifier::BOLD),
        );

        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = fit(&name, name_width as usize);
        let name_style =
            Style::default()
                .bg(background)
                .fg(if selected { t.accent } else { t.text });
        let name_style = if selected {
            name_style.add_modifier(Modifier::BOLD)
        } else {
            name_style
        };
        buf.set_stringn(
            inner.x + marker_width,
            y,
            &name,
            name_width as usize,
            name_style,
        );

        if dir_width > 2 {
            let dir = path.parent().map(models::short_path).unwrap_or_default();
            let dir = fit_tail(&dir, dir_width as usize);
            buf.set_stringn(
                inner.x + marker_width + name_width + gap,
                y,
                &dir,
                dir_width as usize,
                Style::default().bg(background).fg(t.dim),
            );
        }

        hits.push(Hitbox {
            rect: row(inner, y),
            target: HitTarget::Suggestion(index),
        });
    }
}

fn fit(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let length = text.chars().count();
    if length <= width {
        return text.to_owned();
    }
    let mut shortened: String = text.chars().take(width.saturating_sub(1)).collect();
    shortened.push('…');
    shortened
}

fn fit_tail(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let length = text.chars().count();
    if length <= width {
        return text.to_owned();
    }
    let mut shortened = String::from("…");
    shortened.extend(text.chars().skip(length + 1 - width));
    shortened
}

fn row(inner: Rect, y: u16) -> Rect {
    Rect {
        x: inner.x,
        y,
        width: inner.width,
        height: 1,
    }
}

fn block_rect(x: u16, y: u16, width: u16, height: u16) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn percent(used: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
    }
}

fn gib(bytes: u64) -> f32 {
    bytes as f64 as f32 / 1_073_741_824.0
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }

    let mut output = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            output.push(String::new());
            continue;
        }

        let mut line = String::new();
        let mut line_width = 0usize;

        for word in raw_line.split_whitespace() {
            let word_width = word.chars().count();
            if word_width > width {
                if !line.is_empty() {
                    output.push(std::mem::take(&mut line));
                    line_width = 0;
                }
                let chars: Vec<char> = word.chars().collect();
                for chunk in chars.chunks(width) {
                    output.push(chunk.iter().collect());
                }
                continue;
            }

            if line.is_empty() {
                line.push_str(word);
                line_width = word_width;
            } else if line_width + 1 + word_width <= width {
                line.push(' ');
                line.push_str(word);
                line_width += 1 + word_width;
            } else {
                output.push(std::mem::take(&mut line));
                line.push_str(word);
                line_width = word_width;
            }
        }

        if !line.is_empty() {
            output.push(line);
        }
    }

    if output.is_empty() {
        output.push(String::new());
    }
    output
}

fn log_marker(kind: LogKind, t: &Palette) -> (&'static str, Style) {
    match kind {
        LogKind::Out => ("· ", Style::default().fg(t.text).bg(t.panel)),
        LogKind::Err => ("! ", Style::default().fg(t.text).bg(t.panel)),
        LogKind::Info => ("› ", Style::default().fg(t.accent).bg(t.panel)),
        LogKind::Warn => ("▲ ", Style::default().fg(t.yellow).bg(t.panel)),
        LogKind::Error => (
            "✖ ",
            Style::default()
                .fg(t.red)
                .bg(t.panel)
                .add_modifier(Modifier::BOLD),
        ),
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum MetricKind {
    Cpu,
    Ram,
    Swap,
    Vram,
    Temp,
}

impl MetricKind {
    fn color(self, value: f32, t: &Palette) -> Color {
        match self {
            Self::Cpu => {
                if value < 80.0 {
                    t.accent
                } else if value < 90.0 {
                    t.yellow
                } else if value < 96.0 {
                    t.orange
                } else {
                    t.red
                }
            }
            Self::Ram => {
                if value < 85.0 {
                    t.accent
                } else if value < 93.0 {
                    t.yellow
                } else {
                    t.red
                }
            }
            Self::Swap => {
                if value < 80.0 {
                    t.accent
                } else if value < 93.0 {
                    t.yellow
                } else {
                    t.red
                }
            }
            Self::Vram => {
                if value < 85.0 {
                    t.accent
                } else if value < 93.0 {
                    t.yellow
                } else if value < 97.0 {
                    t.orange
                } else {
                    t.red
                }
            }
            Self::Temp => {
                if value < 70.0 {
                    t.accent
                } else if value < 80.0 {
                    t.yellow
                } else if value < 88.0 {
                    t.orange
                } else {
                    t.red
                }
            }
        }
    }
}

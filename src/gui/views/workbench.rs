//! Local sized workbench until the pinned perch-ui revision exports it.
use gpui::{
    AnyElement, App, ClickEvent, Corners, ElementId, FontWeight, MouseButton, Pixels, SharedString,
    Window, div, prelude::*, relative,
};
use perch_ui::{
    color::Color,
    components::{SettingsWorkbenchFooter, apply_stateful_corners, settings_nav_track, status_dot},
    icons::{IconName, svg_icon},
    theme::{ThemePalette, ui_length},
};
use std::rc::Rc;

#[allow(clippy::too_many_arguments)]
pub(super) fn settings_workbench_modal_sized(
    p: &ThemePalette,
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    nav_eyebrow: impl Into<SharedString>,
    selected_nav_idx: usize,
    nav_items: Vec<AnyElement>,
    rail_footer: SettingsWorkbenchFooter,
    pane_content: impl IntoElement,
    bottom_feedback: Option<AnyElement>,
    progress: f32,
    interactive: bool,
    scrim_corners: Corners<Pixels>,
    modal_width: f32,
    modal_height: f32,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let el_id: ElementId = id.into();
    let scrim_id = (el_id.clone(), "perch-settings-scrim");
    let close_x_id = (el_id.clone(), "perch-settings-close-x");
    let nav_scroll_id = (el_id.clone(), "perch-settings-nav-scroll");
    let nav_track_id = (el_id.clone(), "perch-settings-nav-track");
    let content_scroll_id = (el_id.clone(), "perch-settings-content-scroll");

    let title: SharedString = title.into();
    let subtitle: SharedString = subtitle.into();
    let nav_eyebrow: SharedString = nav_eyebrow.into();
    let prog = progress.clamp(0.0, 1.0);
    let has_bottom_feedback = bottom_feedback.is_some();
    let on_close = Rc::new(on_close);
    let on_close_backdrop = Rc::clone(&on_close);
    let on_close_btn = Rc::clone(&on_close);
    let close_hover = p.theme_color(
        Color::hex_alpha(0x09090b, 0.06),
        Color::hex_alpha(0xffffff, 0.08),
    );
    let scrim_c = p.scrim.alpha(p.scrim.a * prog);

    apply_stateful_corners(div().id(scrim_id), scrim_corners)
        .absolute()
        .inset_0()
        .p(ui_length(20.0))
        .bg(scrim_c)
        .when(interactive, |d| {
            d.occlude()
                .on_mouse_down(MouseButton::Left, move |_, win, cx| {
                    on_close_backdrop(&ClickEvent::default(), win, cx);
                })
        })
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id(el_id)
                .relative()
                .top(ui_length((1.0 - prog) * 14.0))
                .opacity(prog)
                .w(ui_length(modal_width))
                .h(ui_length(modal_height))
                .max_w_full()
                .max_h_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .rounded(ui_length(14.0))
                .border_1()
                .border_color(p.border.to_hsla())
                .bg(p.panel)
                .shadow_xl()
                .when(interactive, |modal| {
                    modal
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_, _, cx| {
                            cx.stop_propagation();
                        })
                })
                // 1. Top 60px Header Bar
                .child(
                    div()
                        .h(ui_length(60.0))
                        .px(ui_length(20.0))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(p.border_subtle.to_hsla())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(ui_length(12.0))
                                .min_w_0()
                                .child(
                                    div()
                                        .w(ui_length(34.0))
                                        .h(ui_length(34.0))
                                        .flex_none()
                                        .rounded(ui_length(10.0))
                                        .bg(p.accent.alpha(0.13))
                                        .border_1()
                                        .border_color(p.accent.alpha(0.22).to_hsla())
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(svg_icon(IconName::Settings, 16.0, p.accent)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(ui_length(2.0))
                                        .child(
                                            div()
                                                .text_size(ui_length(14.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text.to_hsla())
                                                .truncate()
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .text_size(ui_length(12.0))
                                                .text_color(p.subtle_text.to_hsla())
                                                .truncate()
                                                .child(subtitle),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id(close_x_id)
                                .w(ui_length(28.0))
                                .h(ui_length(28.0))
                                .flex_none()
                                .rounded(ui_length(7.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(close_hover))
                                .on_click(move |ev, win, cx| on_close_btn(ev, win, cx))
                                .child(svg_icon(IconName::X, 15.0, p.muted)),
                        ),
                )
                // 2. Two-Column Split Body (206px Category Rail + Scrollable Settings Canvas)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .child(
                            div()
                                .w(ui_length(206.0))
                                .max_w(relative(0.35))
                                .flex_none()
                                .when(!has_bottom_feedback, |d| d.rounded_bl(ui_length(13.0)))
                                .bg(p.panel)
                                .border_r_1()
                                .border_color(p.border_subtle.to_hsla())
                                .p(ui_length(12.0))
                                .flex()
                                .flex_col()
                                .justify_between()
                                .child(
                                    div()
                                        .id(nav_scroll_id)
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .flex()
                                        .flex_col()
                                        .gap(ui_length(6.0))
                                        .child(
                                            div()
                                                .px(ui_length(12.0))
                                                .pb(ui_length(4.0))
                                                .text_size(ui_length(10.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.subtle_text.to_hsla())
                                                .child(nav_eyebrow),
                                        )
                                        .child(settings_nav_track(
                                            p,
                                            nav_track_id,
                                            selected_nav_idx,
                                            nav_items,
                                        )),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .pt(ui_length(12.0))
                                        .border_t_1()
                                        .border_color(p.border_subtle.to_hsla())
                                        .px(ui_length(8.0))
                                        .flex()
                                        .flex_col()
                                        .gap(ui_length(6.0))
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .justify_between()
                                                .gap(ui_length(6.0))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(ui_length(6.0))
                                                        .child(status_dot(
                                                            rail_footer.status_color,
                                                            rail_footer.status_pulse,
                                                            rail_footer.status_pulse.is_some(),
                                                        ))
                                                        .child(
                                                            div()
                                                                .text_size(ui_length(11.8))
                                                                .text_color(p.muted.to_hsla())
                                                                .child(rail_footer.status_text),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(ui_length(11.5))
                                                        .text_color(p.subtle_text.to_hsla())
                                                        .child(rail_footer.summary_text),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .font_family("monospace")
                                                .text_size(ui_length(11.5))
                                                .text_color(p.subtle_text.to_hsla())
                                                .child(rail_footer.version_text),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .id(content_scroll_id)
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .when(!has_bottom_feedback, |d| d.rounded_br(ui_length(13.0)))
                                .overflow_y_scroll()
                                .bg(p.background)
                                .p(ui_length(24.0))
                                .child(pane_content),
                        ),
                )
                .when_some(bottom_feedback, |modal, bar| modal.child(bar)),
        )
}

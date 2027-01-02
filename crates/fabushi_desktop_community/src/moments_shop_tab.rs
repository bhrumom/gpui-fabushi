//! Integrated WeChat-Shop-style (`微信小店`) Goods (`商品`) tab inside Fabushi Moments (`动态`).
//!
//! Features:
//! - Top action bar: `上架商品` (inline create/edit form) + status pills (`在售`, `已下架`, `全部`) + `刷新`
//! - Inline WeChat-Shop-style goods editor wired to `ActiveCommunityInput` (English + CJK IME,
//!   exact cent parsing via `parse_price_to_cents`, live `format_price_cny` preview, status toggle)
//! - Product cards with 72×72 cover thumbnail, seller attribution, warm-accent price,
//!   stock & sales metadata, status pill, and owner actions (`编辑`, `下架`/`上架`, `删除`).

use gpui::prelude::FluentBuilder;
use gpui::*;
use fabushi_proto::fabushi_shop_contracts::{
    DEFAULT_SHOP_CURRENCY, FabushiShopGoodsDto, FabushiShopGoodsStatus, format_price_cny,
    parse_price_to_cents,
};

use fabushi_desktop_ui::i18n::tr_str;
use fabushi_desktop_ui::theme::TdesktopThemePalette;

use super::editorial_feed_controls::EditorialFeedDisplayMode;
use super::moments_header::{
    render_moments_action_link, render_moments_form_actions, render_moments_form_header,
    render_moments_multiline_field, render_moments_refresh_chip, render_moments_single_line_field,
    resolve_moment_image_source,
};
use super::moments_state::MomentsShopFilter;
use super::state::{ActiveCommunityInput, CommunityWorkspaceAction};
use super::workspace::CommunityWorkspace;

const SHOP_PRICE_ACCENT_HEX: u32 = 0xFA5151;

/// Renders the integrated Moments `商品` tab body directly below the underline tabs bar.
pub(super) fn render_moments_shop_tab(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let side_pad = if docked { 12.0 } else { 16.0 };
    let moments = &ws.state.moments;

    let scoped_actor = moments.scoped_works_actor(is_zh);
    let can_author = moments.can_author_works_in_current_view(is_zh);
    let actor_goods: Vec<&FabushiShopGoodsDto> = moments.actor_scoped_shop_goods(is_zh);
    let visible_goods: Vec<&FabushiShopGoodsDto> = actor_goods
        .iter()
        .copied()
        .filter(|g| matches_shop_filter(g.status, moments.shop_filter))
        .collect();

    let mut root = div()
        .id("moments-shop-tab-root")
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .bg(ob.bg_canvas())
        .child(render_shop_action_bar(
            moments.shop_editor.open,
            moments.shop_filter,
            moments.shop_loading,
            can_author,
            side_pad,
            &pal,
            lang,
            cx,
        ));

    if (can_author || moments.shop_editor.editing_goods_id.is_some()) && moments.shop_editor.open {
        root = root.child(render_shop_editor_form(ws, mode, side_pad, cx));
    }

    if let Some(ref err) = moments.shop_error {
        root = root.child(super::moments_header::render_moments_dismissible_notice(
            "moments-shop-err-dismiss",
            err.clone(),
            side_pad,
            &pal,
            Box::new(|this, cx| {
                this.state.moments.shop_error = None;
                cx.notify();
            }),
            cx,
        ));
    }

    if moments.shop_loading && moments.shop_goods.is_empty() {
        root = root.child(
            div()
                .w_full()
                .py(px(42.0))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .text_color(ob.text_muted())
                .child(tr_str(lang, "正在加载商品列表…", "Loading shop listings…")),
        );
    } else if visible_goods.is_empty() {
        root = root.child(render_shop_empty_state(
            !actor_goods.is_empty() && moments.shop_filter != MomentsShopFilter::All,
            scoped_actor.as_ref().map(|a| a.display_name.as_str()),
            can_author,
            &pal,
            lang,
            cx,
        ));
    } else {
        let mut list = div().w_full().min_w(px(0.0)).flex().flex_col();
        for (idx, goods) in visible_goods.iter().copied().enumerate() {
            list = list.child(render_shop_goods_card(
                goods,
                idx,
                moments.can_manage_shop_goods(goods),
                &ws.media_base_url,
                side_pad,
                &pal,
                lang,
                is_zh,
                cx,
            ));
        }
        root = root.child(list);
    }

    root.into_any_element()
}

pub(crate) fn matches_shop_filter(
    status: FabushiShopGoodsStatus,
    filter: MomentsShopFilter,
) -> bool {
    match filter {
        MomentsShopFilter::OnSale => status == FabushiShopGoodsStatus::OnSale,
        MomentsShopFilter::OffShelf => matches!(
            status,
            FabushiShopGoodsStatus::OffShelf
                | FabushiShopGoodsStatus::Draft
                | FabushiShopGoodsStatus::SoldOut
        ),
        MomentsShopFilter::All => true,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_shop_action_bar(
    editor_open: bool,
    active_filter: MomentsShopFilter,
    loading: bool,
    can_author: bool,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let filter_pills = [
        (
            "moments-shop-filter-onsale",
            MomentsShopFilter::OnSale,
            tr_str(lang, "在售", "On Sale"),
        ),
        (
            "moments-shop-filter-offshelf",
            MomentsShopFilter::OffShelf,
            tr_str(lang, "已下架", "Off Shelf"),
        ),
        (
            "moments-shop-filter-all",
            MomentsShopFilter::All,
            tr_str(lang, "全部", "All"),
        ),
    ];

    let mut pills = div().flex().items_center().gap(px(5.0));
    for (id, filter_val, label) in filter_pills {
        pills = pills.child(super::moments_header::render_moments_filter_pill(
            id,
            label,
            active_filter == filter_val,
            pal,
            Box::new(move |this, cx| {
                this.state.moments.shop_filter = filter_val;
                cx.notify();
            }),
            cx,
        ));
    }

    div()
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(10.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap(px(10.0))
                .when(can_author, |row| {
                    row.child(render_moments_action_link(
                        "moments-shop-create-toggle",
                        tr_str(lang, "上架商品", "List Product"),
                        editor_open,
                        false,
                        pal,
                        Box::new(|this, cx| this.open_moments_shop_create_editor(cx)),
                        cx,
                    ))
                })
                .child(pills),
        )
        .child(render_moments_refresh_chip(
            "moments-shop-refresh-btn",
            CommunityWorkspaceAction::RefreshShopGoods,
            loading,
            pal,
            lang,
            cx,
        ))
        .into_any_element()
}

fn render_shop_editor_form(
    ws: &CommunityWorkspace,
    mode: EditorialFeedDisplayMode,
    side_pad: f32,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let pal = ws.palette;
    let ob = pal.openbot_palette();
    let lang = ws.language_id.as_str();
    let is_zh = lang.starts_with("zh");
    let docked = mode == EditorialFeedDisplayMode::DockedSidebar;
    let ed = &ws.state.moments.shop_editor;
    let is_editing = ed.editing_goods_id.is_some();
    let active_identity = ws.state.moments.works_author_identity(is_zh);
    let price_preview = parse_price_to_cents(ed.price_yuan.trim())
        .map(|cents| format_price_cny(cents, DEFAULT_SHOP_CURRENCY));
    let can_submit = !ed.submitting && !ed.title.trim().is_empty() && price_preview.is_some();
    let price_label = match price_preview.as_deref() {
        Some(formatted) => format!("{} ({formatted})", tr_str(lang, "售价 ¥ *", "Price ¥ *")),
        None => tr_str(lang, "售价 ¥ *", "Price ¥ *").to_string(),
    };

    div()
        .id("moments-shop-editor-form")
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(12.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .bg(ob.bg_surface())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .flex()
        .flex_col()
        .gap(px(9.0))
        .child(render_moments_form_header(
            "moments-shop-editor-close",
            if is_editing {
                tr_str(lang, "编辑商品", "Edit Product")
            } else {
                tr_str(lang, "上架新商品", "List New Product")
            },
            (!is_editing).then(|| active_identity.display_name),
            &pal,
            Box::new(|this, cx| this.close_moments_shop_editor(cx)),
            cx,
        ))
        .child(render_moments_single_line_field(
            "moments-shop-title-input",
            tr_str(lang, "商品名称 *", "Product Title *"),
            &ed.title,
            tr_str(
                lang,
                "例如：精选电子书合集 / 定制咨询服务",
                "e.g. Curated Starter Kit",
            ),
            ActiveCommunityInput::MomentShopTitle,
            ed.submitting,
            ws,
            mode,
            cx,
        ))
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .when(docked, |el| el.flex_col())
                .gap(px(8.0))
                .child(render_moments_single_line_field(
                    "moments-shop-price-input",
                    price_label,
                    &ed.price_yuan,
                    tr_str(lang, "例如 19.90（0 表示免费）", "e.g. 19.90 (0 for free)"),
                    ActiveCommunityInput::MomentShopPriceYuan,
                    ed.submitting,
                    ws,
                    mode,
                    cx,
                ))
                .child(render_moments_single_line_field(
                    "moments-shop-stock-input",
                    tr_str(lang, "库存数量", "Stock"),
                    &ed.stock,
                    "99",
                    ActiveCommunityInput::MomentShopStock,
                    ed.submitting,
                    ws,
                    mode,
                    cx,
                )),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .when(docked, |el| el.flex_col())
                .gap(px(8.0))
                .child(render_moments_single_line_field(
                    "moments-shop-category-input",
                    tr_str(lang, "商品分类", "Category"),
                    &ed.category,
                    tr_str(
                        lang,
                        "general / digital / physical",
                        "general / digital / physical",
                    ),
                    ActiveCommunityInput::MomentShopCategory,
                    ed.submitting,
                    ws,
                    mode,
                    cx,
                ))
                .child(render_moments_single_line_field(
                    "moments-shop-cover-input",
                    tr_str(lang, "封面图片 URL（可选）", "Cover Image URL (Optional)"),
                    &ed.cover_image_url,
                    "https://... or /api/v1/media/...",
                    ActiveCommunityInput::MomentShopCoverUrl,
                    ed.submitting,
                    ws,
                    mode,
                    cx,
                )),
        )
        .child(render_moments_multiline_field(
            "moments-shop-desc-input",
            tr_str(lang, "商品描述", "Description"),
            &ed.description,
            tr_str(
                lang,
                "介绍商品规格、交付方式或亮点…（Shift+Enter 换行）",
                "Describe specs, delivery details, or highlights…",
            ),
            62.0,
            ActiveCommunityInput::MomentShopDescription,
            ed.submitting,
            ws,
            mode,
            cx,
        ))
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ob.text_secondary())
                                .child(tr_str(lang, "发布范围", "Visibility")),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.0))
                                .child(super::moments_header::render_moments_filter_pill(
                                    "moments-shop-vis-public",
                                    tr_str(
                                        lang,
                                        "公开（官方 AI 审核通过即上架）",
                                        "Public (Official AI Auto-Publish)",
                                    ),
                                    ed.visibility.is_public(),
                                    &pal,
                                    Box::new(|this, cx| {
                                        this.state.moments.shop_editor.visibility =
                                            fabushi_proto::moderation_contracts::ContentVisibility::Public;
                                        cx.notify();
                                    }),
                                    cx,
                                ))
                                .child(super::moments_header::render_moments_filter_pill(
                                    "moments-shop-vis-private",
                                    tr_str(
                                        lang,
                                        "仅自己可见（免审核）",
                                        "Private · Only Me (No Review)",
                                    ),
                                    ed.visibility.is_private(),
                                    &pal,
                                    Box::new(|this, cx| {
                                        this.state.moments.shop_editor.visibility =
                                            fabushi_proto::moderation_contracts::ContentVisibility::Private;
                                        cx.notify();
                                    }),
                                    cx,
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(ob.text_muted())
                        .child(if ed.visibility.is_private() {
                            tr_str(
                                lang,
                                "仅自己可见：免审核且不会展示在公开商品广场。",
                                "Private: bypasses AI review and stays hidden from public storefronts.",
                            )
                        } else {
                            tr_str(
                                lang,
                                "公开商品由 Fabushi 官方订阅模型 AI 审核，通过即自动上架（不支持本地/免费模型）。",
                                "Public products are audited by Fabushi official subscription models and go live automatically.",
                            )
                        }),
                ),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(super::moments_header::render_moments_filter_pill(
                            "moments-shop-status-onsale",
                            tr_str(lang, "立即上架", "On Sale"),
                            ed.status == FabushiShopGoodsStatus::OnSale,
                            &pal,
                            Box::new(|this, cx| {
                                this.state.moments.shop_editor.status =
                                    FabushiShopGoodsStatus::OnSale;
                                cx.notify();
                            }),
                            cx,
                        ))
                        .child(super::moments_header::render_moments_filter_pill(
                            "moments-shop-status-draft",
                            tr_str(lang, "存为草稿", "Save Draft"),
                            ed.status == FabushiShopGoodsStatus::Draft,
                            &pal,
                            Box::new(|this, cx| {
                                this.state.moments.shop_editor.status =
                                    FabushiShopGoodsStatus::Draft;
                                cx.notify();
                            }),
                            cx,
                        )),
                )
                .child(render_moments_form_actions(
                    "moments-shop-editor-cancel",
                    "moments-shop-editor-submit",
                    if ed.submitting {
                        tr_str(lang, "提交中…", "Saving…")
                    } else if is_editing {
                        tr_str(lang, "保存修改", "Save Changes")
                    } else if ed.visibility.is_private() {
                        tr_str(lang, "私密保存（免审核）", "Save Privately")
                    } else {
                        tr_str(lang, "确认上架", "Publish")
                    },
                    can_submit,
                    &pal,
                    lang,
                    Box::new(|this, cx| this.close_moments_shop_editor(cx)),
                    Box::new(|this, cx| this.submit_moments_shop_editor(cx)),
                    cx,
                )),
        )
        .when_some(ed.error.clone(), |col, err| {
            col.child(div().text_size(px(11.5)).text_color(ob.danger()).child(err))
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_shop_goods_card(
    goods: &FabushiShopGoodsDto,
    idx: usize,
    can_manage: bool,
    media_base_url: &str,
    side_pad: f32,
    pal: &TdesktopThemePalette,
    lang: &str,
    is_zh: bool,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let ob = pal.openbot_palette();
    let cover_url = goods
        .cover_image_url
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| goods.images.first().map(String::as_str));
    let cover_src = resolve_moment_image_source(media_base_url, cover_url, None);
    let has_cover_src = cover_src.is_some();

    let price_str = format_price_cny(goods.price_cents, &goods.currency);
    let is_bot_seller = goods.seller_kind.eq_ignore_ascii_case("bot");
    let seller_label = if goods.seller_name.trim().is_empty() {
        tr_str(lang, "小店掌柜", "Seller").to_string()
    } else {
        goods.seller_name.clone()
    };
    let status_text = if is_zh {
        goods.status.display_label()
    } else {
        match goods.status {
            FabushiShopGoodsStatus::OnSale => "On Sale",
            FabushiShopGoodsStatus::OffShelf => "Off Shelf",
            FabushiShopGoodsStatus::SoldOut => "Sold Out",
            FabushiShopGoodsStatus::Draft => "Draft",
        }
    };
    let (status_bg, status_fg) = match goods.status {
        FabushiShopGoodsStatus::OnSale => (
            TdesktopThemePalette::rgba_with_alpha(0x22C55E, 0.14),
            ob.success(),
        ),
        FabushiShopGoodsStatus::SoldOut => (
            TdesktopThemePalette::rgba_with_alpha(0xF59E0B, 0.16),
            ob.warning(),
        ),
        FabushiShopGoodsStatus::OffShelf | FabushiShopGoodsStatus::Draft => {
            (ob.bg_control(), ob.text_muted())
        }
    };
    let stock_sales = if is_zh {
        format!("库存 {} · 已售 {}", goods.stock, goods.sales_count)
    } else {
        format!("Stock {} · Sold {}", goods.stock, goods.sales_count)
    };

    let goods_for_edit = goods.clone();
    let gid_toggle = goods.id.clone();
    let status_cur = goods.status;
    let gid_delete = goods.id.clone();

    let cover_thumb = div()
        .w(px(72.0))
        .h(px(72.0))
        .flex_shrink_0()
        .rounded(px(10.0))
        .overflow_hidden()
        .bg(ob.bg_surface())
        .border_1()
        .border_color(ob.border_hairline())
        .flex()
        .items_center()
        .justify_center()
        .when_some(cover_src, |el, src| {
            el.child(img(src).size_full().object_fit(ObjectFit::Cover))
        })
        .when(!has_cover_src, |el| {
            el.child(div().text_size(px(26.0)).child("🛍"))
        });

    div()
        .id(SharedString::from(format!("moments-shop-goods-{idx}")))
        .w_full()
        .min_w(px(0.0))
        .px(px(side_pad))
        .py(px(12.0))
        .border_b_1()
        .border_color(ob.border_hairline())
        .bg(ob.bg_canvas())
        .hover(|s| s.bg(ob.hover()))
        .flex()
        .items_start()
        .gap(px(12.0))
        .child(cover_thumb)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(4.5))
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(14.5))
                                .line_height(px(19.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(ob.text_primary())
                                .child(goods.title.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.5))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(status_bg)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(status_fg)
                                .child(status_text),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(ob.text_muted())
                                .child(seller_label),
                        )
                        .when(is_bot_seller, |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(4.5))
                                    .py(px(0.5))
                                    .rounded(px(4.0))
                                    .bg(ob.accent_soft())
                                    .text_size(px(9.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(ob.accent_text())
                                    .child("BOT"),
                            )
                        })
                        .when(!goods.category.trim().is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .text_color(ob.text_dim())
                                    .child(format!("· {}", goods.category)),
                            )
                        }),
                )
                .when(!goods.description.trim().is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.0))
                            .text_color(ob.text_secondary())
                            .child(goods.description.clone()),
                    )
                })
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .pt(px(2.0))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .text_size(px(15.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(rgb(SHOP_PRICE_ACCENT_HEX))
                                        .child(price_str),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(ob.text_muted())
                                        .child(stock_sales),
                                ),
                        )
                        .when(!can_manage, |row| {
                            let gid_rep = goods.id.clone();
                            let title_rep = goods.title.clone();
                            row.child(render_shop_owner_btn(
                                SharedString::from(format!("moments-shop-report-{idx}")),
                                tr_str(lang, "举报", "Report"),
                                ob.bg_control(),
                                ob.bg_control_hover(),
                                ob.text_muted(),
                                Box::new(move |this, cx| {
                                    this.emit_action(
                                        CommunityWorkspaceAction::OpenContentReportModal {
                                            domain: fabushi_proto::moderation_contracts::ModerationContentDomain::Product,
                                            target_id: gid_rep.clone(),
                                            target_title: title_rep.clone(),
                                        },
                                        cx,
                                    );
                                }),
                                cx,
                            ))
                        })
                        .when(can_manage, |row| {
                            let toggle_label = if status_cur == FabushiShopGoodsStatus::OnSale {
                                tr_str(lang, "下架", "Delist")
                            } else {
                                tr_str(lang, "上架", "List")
                            };
                            row.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.0))
                                    .child(render_shop_owner_btn(
                                        SharedString::from(format!("moments-shop-edit-{idx}")),
                                        tr_str(lang, "编辑", "Edit"),
                                        ob.bg_control(),
                                        ob.bg_control_hover(),
                                        ob.text_primary(),
                                        Box::new(move |this, cx| {
                                            this.open_moments_shop_edit_editor(
                                                goods_for_edit.clone(),
                                                cx,
                                            );
                                        }),
                                        cx,
                                    ))
                                    .child(render_shop_owner_btn(
                                        SharedString::from(format!("moments-shop-toggle-{idx}")),
                                        toggle_label,
                                        ob.bg_control(),
                                        ob.bg_control_hover(),
                                        ob.accent_text(),
                                        Box::new(move |this, cx| {
                                            this.toggle_moments_shop_goods_status(
                                                gid_toggle.clone(),
                                                status_cur,
                                                cx,
                                            );
                                        }),
                                        cx,
                                    ))
                                    .child(render_shop_owner_btn(
                                        SharedString::from(format!("moments-shop-del-{idx}")),
                                        tr_str(lang, "删除", "Delete"),
                                        Rgba::default(),
                                        ob.hover(),
                                        ob.danger(),
                                        Box::new(move |this, cx| {
                                            this.delete_moments_shop_goods(gid_delete.clone(), cx);
                                        }),
                                        cx,
                                    )),
                            )
                        }),
                ),
        )
        .into_any_element()
}

fn render_shop_owner_btn(
    id: SharedString,
    label: &'static str,
    bg: Rgba,
    hover_bg: Rgba,
    fg: Rgba,
    on_click: Box<dyn Fn(&mut CommunityWorkspace, &mut Context<CommunityWorkspace>)>,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(6.0))
        .bg(bg)
        .hover(move |s| s.bg(hover_bg))
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                on_click(this, cx);
            }),
        )
        .child(label)
        .into_any_element()
}

fn render_shop_empty_state(
    filtered_out: bool,
    scoped_actor_name: Option<&str>,
    can_author: bool,
    pal: &TdesktopThemePalette,
    lang: &str,
    cx: &mut Context<CommunityWorkspace>,
) -> AnyElement {
    let is_zh = lang.starts_with("zh");
    let mut actions = Vec::new();
    if filtered_out {
        actions.push(super::moments_header::render_moments_pill_button(
            "moments-shop-empty-show-all",
            tr_str(lang, "查看全部商品", "Show All"),
            false,
            pal,
            Box::new(|this, cx| {
                this.state.moments.shop_filter = MomentsShopFilter::All;
                cx.notify();
            }),
            cx,
        ));
    }
    if can_author {
        actions.push(super::moments_header::render_moments_pill_button(
            "moments-shop-empty-create-btn",
            tr_str(lang, "上架商品", "List Product"),
            true,
            pal,
            Box::new(|this, cx| this.open_moments_shop_create_editor(cx)),
            cx,
        ));
    }

    let title = if filtered_out {
        tr_str(lang, "当前筛选下暂无商品", "No products in this status").to_string()
    } else if let Some(name) = scoped_actor_name.filter(|s| !s.trim().is_empty()) {
        if is_zh {
            format!("{name} 还没有上架商品")
        } else {
            format!("No products from {name} yet")
        }
    } else {
        tr_str(lang, "小店还没有商品", "No products listed yet").to_string()
    };
    let subtitle = if scoped_actor_name.is_some() && !can_author {
        tr_str(
            lang,
            "TA 上架的商品会展示在这里。",
            "Products listed by this account will appear here.",
        )
    } else {
        tr_str(
            lang,
            "点击「上架商品」发布你的第一件好物，也可以让 AI Bot 通过商品工具自动为你上架和管理库存。",
            "Click List Product to add your first item, or let an AI Bot manage your storefront.",
        )
    };

    super::moments_header::render_moments_empty_card(
        div().text_size(px(28.0)).child("🛍").into_any_element(),
        title,
        subtitle,
        actions,
        pal,
    )
}

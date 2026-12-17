//! DX cluster table view, modelled on Wavelog's DX cluster bandmap.
//!
//! Filtering is intentionally simple: spotter region (`de` continent), mode
//! category (CW / Digital / SSB), and band. Age uses the same max-age setting
//! as the panadapter overlay. Clicking a row tunes to the spotted frequency.

use std::cmp::Ordering;

use eframe::egui::{self, RichText};
use egui_extras::{Column, TableBuilder};
use scu_wavelog::DxSpot;

use super::ScuApp;
use crate::theme;

/// Standard HF bands shown in the band selector even when they have no spots.
const STANDARD_BANDS: &[&str] = &[
    "160m", "80m", "60m", "40m", "30m", "20m", "17m", "15m", "12m", "10m", "6m",
];
const EXTRA_BANDS: &[&str] = &["4m", "2m", "70cm"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DxRegionFilter {
    #[default]
    World,
    Af,
    An,
    As,
    Eu,
    Na,
    Oc,
    Sa,
}

impl DxRegionFilter {
    pub const ALL: [DxRegionFilter; 8] = [
        DxRegionFilter::World,
        DxRegionFilter::Af,
        DxRegionFilter::An,
        DxRegionFilter::As,
        DxRegionFilter::Eu,
        DxRegionFilter::Na,
        DxRegionFilter::Oc,
        DxRegionFilter::Sa,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DxRegionFilter::World => "World",
            DxRegionFilter::Af => "AF",
            DxRegionFilter::An => "AN",
            DxRegionFilter::As => "AS",
            DxRegionFilter::Eu => "EU",
            DxRegionFilter::Na => "NA",
            DxRegionFilter::Oc => "OC",
            DxRegionFilter::Sa => "SA",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DxModeFilter {
    #[default]
    All,
    Cw,
    Digital,
    Ssb,
}

impl DxModeFilter {
    pub const ALL: [DxModeFilter; 4] = [
        DxModeFilter::All,
        DxModeFilter::Cw,
        DxModeFilter::Digital,
        DxModeFilter::Ssb,
    ];

    pub fn label(self) -> &'static str {
        match self {
            DxModeFilter::All => "All",
            DxModeFilter::Cw => "CW",
            DxModeFilter::Digital => "Digital",
            DxModeFilter::Ssb => "SSB",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DxSortColumn {
    Age,
    Band,
    #[default]
    Frequency,
    Mode,
    Dx,
    Cont,
    Entity,
    Spotter,
    SpotterCont,
    Special,
    Message,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DxSort {
    pub column: DxSortColumn,
    pub descending: bool,
}

/// Band label for a spot, falling back to the frequency when the cache left
/// the band field empty.
pub fn spot_band(spot: &DxSpot) -> &str {
    let band = spot.band.trim();
    if !band.is_empty() {
        return band;
    }
    if let Some(band) = scu_cat::band_for_hz(spot.frequency_hz) {
        return band.name;
    }
    match spot.frequency_hz {
        144_000_000..=148_000_000 => "2m",
        430_000_000..=440_000_000 => "70cm",
        _ => "Other",
    }
}

/// Coarse mode category. Uses the cache's `mode` field, falling back to the
/// submode text when the cache did not classify it.
pub fn spot_mode_filter(spot: &DxSpot) -> DxModeFilter {
    match spot.mode.trim().to_ascii_lowercase().as_str() {
        "cw" => DxModeFilter::Cw,
        "digi" | "digital" => DxModeFilter::Digital,
        "phone" | "ssb" | "voice" => DxModeFilter::Ssb,
        _ => {
            let submode = spot.submode.trim().to_ascii_uppercase();
            if submode.contains("CW") {
                DxModeFilter::Cw
            } else if submode.contains("FT")
                || submode.contains("RTTY")
                || submode.contains("PSK")
                || submode.contains("DIGI")
                || submode.contains("JS8")
                || submode.contains("SSTV")
                || submode.contains("WSPR")
                || submode.contains("MFSK")
                || submode.contains("JT")
            {
                DxModeFilter::Digital
            } else {
                DxModeFilter::Ssb
            }
        }
    }
}

/// Display label for the table's Mode column.
pub fn spot_mode_label(spot: &DxSpot) -> String {
    let submode = spot.submode.trim();
    if !submode.is_empty() {
        return submode.to_ascii_uppercase();
    }
    match spot_mode_filter(spot) {
        DxModeFilter::Cw => "CW".to_string(),
        DxModeFilter::Digital => "DIGI".to_string(),
        DxModeFilter::Ssb => "SSB".to_string(),
        DxModeFilter::All => String::new(),
    }
}

pub fn matches_region(spot: &DxSpot, filter: DxRegionFilter) -> bool {
    match filter {
        DxRegionFilter::World => true,
        _ => spot.spotter_continent.eq_ignore_ascii_case(filter.label()),
    }
}

pub fn matches_mode(spot: &DxSpot, filter: DxModeFilter) -> bool {
    filter == DxModeFilter::All || spot_mode_filter(spot) == filter
}

pub fn matches_band(spot: &DxSpot, band: Option<&str>) -> bool {
    match band {
        None => true,
        Some(band) => spot_band(spot).eq_ignore_ascii_case(band),
    }
}

/// Radio mode to apply when tuning to `spot`, derived from the cluster's
/// reported mode/submode. Returns `None` when the spot carries no usable mode.
pub(super) fn spot_radio_mode(spot: &DxSpot) -> Option<scu_cat::Mode> {
    let hz = spot.frequency_hz;
    let submode = spot.submode.trim();
    if !submode.is_empty() {
        if let Some(mode) = scu_wavelog::mode_from_wavelog(submode, hz) {
            return Some(mode);
        }
    }
    let mode = spot.mode.trim();
    if !mode.is_empty() {
        return scu_wavelog::mode_from_wavelog(mode, hz);
    }
    None
}

pub fn matches_age(spot: &DxSpot, max_age_minutes: u32, now_unix: u64) -> bool {
    let max_age_secs = u64::from(max_age_minutes) * 60;
    if max_age_secs == 0 {
        return true;
    }
    spot.when_unix
        .is_none_or(|when| now_unix.saturating_sub(when) <= max_age_secs)
}

fn matches_all(
    spot: &DxSpot,
    region: DxRegionFilter,
    mode: DxModeFilter,
    band: Option<&str>,
    max_age_minutes: u32,
    now_unix: u64,
) -> bool {
    matches_age(spot, max_age_minutes, now_unix)
        && matches_region(spot, region)
        && matches_mode(spot, mode)
        && matches_band(spot, band)
}

/// Bands offered in the band selector: the standard HF bands plus any extra
/// bands present in the fetched spot list (VHF/UHF, `Other`).
pub fn band_options(spots: &[DxSpot]) -> Vec<String> {
    let mut options: Vec<String> = STANDARD_BANDS.iter().map(|b| (*b).to_string()).collect();
    for band in EXTRA_BANDS {
        if spots.iter().any(|spot| spot_band(spot) == *band) {
            options.push((*band).to_string());
        }
    }
    let mut other: Vec<String> = spots
        .iter()
        .map(spot_band)
        .filter(|band| {
            !STANDARD_BANDS.contains(band) && !EXTRA_BANDS.contains(band) && *band != "Other"
        })
        .map(str::to_string)
        .collect();
    other.sort();
    other.dedup();
    options.extend(other);
    if spots.iter().any(|spot| spot_band(spot) == "Other") {
        options.push("Other".to_string());
    }
    options
}

fn band_rank(band: &str) -> usize {
    STANDARD_BANDS
        .iter()
        .chain(EXTRA_BANDS.iter())
        .position(|candidate| candidate.eq_ignore_ascii_case(band))
        .unwrap_or(usize::MAX)
}

fn special_summary(spot: &DxSpot) -> String {
    let mut parts = Vec::new();
    if !spot.pota_ref.is_empty() {
        parts.push(format!("POTA {}", spot.pota_ref));
    }
    if !spot.sota_ref.is_empty() {
        parts.push(format!("SOTA {}", spot.sota_ref));
    }
    if !spot.iota_ref.is_empty() {
        parts.push(format!("IOTA {}", spot.iota_ref));
    }
    if !spot.wwff_ref.is_empty() {
        parts.push(format!("WWFF {}", spot.wwff_ref));
    }
    if spot.is_contest {
        parts.push(if spot.contest_name.is_empty() {
            "Contest".to_string()
        } else {
            spot.contest_name.clone()
        });
    }
    parts.join(" · ")
}

fn format_utc_hhmm(unix_secs: u64) -> String {
    let secs = unix_secs % 86_400;
    format!("{:02}:{:02}Z", secs / 3600, (secs % 3600) / 60)
}

fn format_age_minutes(spot: &DxSpot, now_unix: u64) -> String {
    match spot.age_secs(now_unix) {
        Some(secs) => (secs / 60).to_string(),
        None => "-".to_string(),
    }
}

fn format_freq_mhz(spot: &DxSpot) -> String {
    format!("{:.3}", spot.frequency_hz as f64 / 1_000_000.0)
}

fn compare_spots(a: &DxSpot, b: &DxSpot, column: DxSortColumn, now_unix: u64) -> Ordering {
    let ci = |left: &str, right: &str| {
        left.to_ascii_uppercase()
            .cmp(&right.to_ascii_uppercase())
            .then_with(|| left.cmp(right))
    };
    match column {
        DxSortColumn::Age => {
            let key = |spot: &DxSpot| spot.age_secs(now_unix).unwrap_or(u64::MAX);
            key(a).cmp(&key(b))
        }
        DxSortColumn::Band => band_rank(spot_band(a))
            .cmp(&band_rank(spot_band(b)))
            .then_with(|| a.frequency_hz.cmp(&b.frequency_hz)),
        DxSortColumn::Frequency => a.frequency_hz.cmp(&b.frequency_hz),
        DxSortColumn::Mode => spot_mode_label(a).cmp(&spot_mode_label(b)),
        DxSortColumn::Dx => ci(&a.spotted, &b.spotted),
        DxSortColumn::Cont => ci(&a.continent, &b.continent),
        DxSortColumn::Entity => ci(&a.entity, &b.entity),
        DxSortColumn::Spotter => ci(&a.spotter, &b.spotter),
        DxSortColumn::SpotterCont => ci(&a.spotter_continent, &b.spotter_continent),
        DxSortColumn::Special => ci(&special_summary(a), &special_summary(b)),
        DxSortColumn::Message => ci(&a.message, &b.message),
    }
}

fn sort_indices(spots: &[DxSpot], indices: &mut [usize], sort: DxSort, now_unix: u64) {
    indices.sort_by(|&a, &b| {
        let order = compare_spots(&spots[a], &spots[b], sort.column, now_unix);
        if sort.descending {
            order.reverse()
        } else {
            order
        }
    });
}

fn sort_header(
    ui: &mut egui::Ui,
    label: &str,
    column: Option<DxSortColumn>,
    sort: DxSort,
) -> Option<DxSortColumn> {
    match column {
        Some(column) => {
            let active = sort.column == column;
            let arrow = if active {
                if sort.descending {
                    " v"
                } else {
                    " ^"
                }
            } else {
                ""
            };
            let color = if active {
                theme::accent()
            } else {
                theme::text_dim()
            };
            let button = egui::Button::new(
                RichText::new(format!("{label}{arrow}"))
                    .small()
                    .strong()
                    .color(color),
            )
            .frame(false);
            ui.add(button).clicked().then_some(column)
        }
        None => {
            ui.label(
                RichText::new(label)
                    .small()
                    .strong()
                    .color(theme::text_dim()),
            );
            None
        }
    }
}

pub(super) fn ui(app: &mut ScuApp, ui: &mut egui::Ui, scale: f32) {
    let scale = scale.clamp(0.5, 2.5);
    let s = |value: f32| value * scale;
    let now_unix = scu_wavelog::unix_now();
    let max_age = app.settings.dx_max_age_minutes;
    let mut region = app.dx_region_filter;
    let mut mode = app.dx_mode_filter;
    let mut band = app.dx_band_filter.clone();
    let sort = app.dx_sort;
    let mut sort_clicked: Option<DxSortColumn> = None;
    let mut tune_request: Option<(u64, String, Option<scu_cat::Mode>)> = None;

    {
        let spots = app.dx_cluster.spots();
        let total = spots.len();

        // Header status line.
        ui.horizontal_wrapped(|ui| {
            if let Some(last) = app.dx_cluster.last_update {
                let fetched_unix = now_unix.saturating_sub(last.elapsed().as_secs());
                ui.label(
                    RichText::new(format!(
                        "{total} spots fetched @ {}",
                        format_utc_hhmm(fetched_unix)
                    ))
                    .color(theme::text_dim()),
                );
                if let Some(config) = app.dx_cluster.active() {
                    let elapsed = last.elapsed().as_secs();
                    let remaining = (config.poll_interval().as_secs()).saturating_sub(elapsed);
                    ui.label(
                        RichText::new(format!("Next update in {remaining}s"))
                            .small()
                            .color(theme::text_faint()),
                    );
                }
            } else if app.dx_cluster.active().is_some() {
                ui.label(RichText::new("Waiting for first spot fetch…").color(theme::text_dim()));
            } else {
                ui.label(
                    RichText::new("DX cluster feed disabled — enable it in Settings → Wavelog")
                        .color(theme::warn_amber()),
                );
            }
            if let Some(error) = &app.dx_cluster.last_error {
                ui.label(RichText::new(error).small().color(theme::tx_red()));
            }
        });

        // Filters. Counts are faceted: each dimension counts spots matching
        // the other active dimensions, so switching one filter previews the
        // result of the others.
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Region (de):")
                    .small()
                    .color(theme::text_faint()),
            );
            for option in DxRegionFilter::ALL {
                let count = spots
                    .iter()
                    .filter(|spot| {
                        matches_age(spot, max_age, now_unix)
                            && matches_region(spot, option)
                            && matches_mode(spot, mode)
                            && matches_band(spot, band.as_deref())
                    })
                    .count();
                if ui
                    .selectable_label(
                        region == option,
                        RichText::new(format!("{} {count}", option.label())).small(),
                    )
                    .clicked()
                {
                    region = option;
                }
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Mode:").small().color(theme::text_faint()));
            for option in DxModeFilter::ALL {
                let count = spots
                    .iter()
                    .filter(|spot| {
                        matches_age(spot, max_age, now_unix)
                            && matches_region(spot, region)
                            && matches_mode(spot, option)
                            && matches_band(spot, band.as_deref())
                    })
                    .count();
                if ui
                    .selectable_label(
                        mode == option,
                        RichText::new(format!("{} {count}", option.label())).small(),
                    )
                    .clicked()
                {
                    mode = option;
                }
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Band:").small().color(theme::text_faint()));
            let all_bands_count = spots
                .iter()
                .filter(|spot| {
                    matches_age(spot, max_age, now_unix)
                        && matches_region(spot, region)
                        && matches_mode(spot, mode)
                })
                .count();
            if ui
                .selectable_label(
                    band.is_none(),
                    RichText::new(format!("All {all_bands_count}")).small(),
                )
                .clicked()
            {
                band = None;
            }
            for option in band_options(spots) {
                let count = spots
                    .iter()
                    .filter(|spot| {
                        matches_age(spot, max_age, now_unix)
                            && matches_region(spot, region)
                            && matches_mode(spot, mode)
                            && matches_band(spot, Some(option.as_str()))
                    })
                    .count();
                if ui
                    .selectable_label(
                        band.as_deref() == Some(option.as_str()),
                        RichText::new(format!("{option} {count}")).small(),
                    )
                    .clicked()
                {
                    band = Some(option);
                }
            }
        });

        let mut indices: Vec<usize> = (0..spots.len())
            .filter(|&index| {
                matches_all(
                    &spots[index],
                    region,
                    mode,
                    band.as_deref(),
                    max_age,
                    now_unix,
                )
            })
            .collect();
        sort_indices(spots, &mut indices, sort, now_unix);

        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("Showing {} of {total} spots", indices.len()))
                    .small()
                    .color(theme::text_faint()),
            );
            ui.label(
                RichText::new("Click a row to tune to the spotted frequency")
                    .small()
                    .color(theme::text_faint()),
            );
        });

        let table_height = (ui.available_height() - s(4.0)).max(s(80.0));
        let table = TableBuilder::new(ui)
            .id_salt("dx-cluster-table")
            .striped(true)
            .resizable(false)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .max_scroll_height(table_height)
            .column(Column::initial(s(36.0)).at_least(s(28.0)).clip(true))
            .column(Column::initial(s(42.0)).at_least(s(36.0)).clip(true))
            .column(Column::initial(s(60.0)).at_least(s(50.0)).clip(true))
            .column(Column::initial(s(48.0)).at_least(s(40.0)).clip(true))
            .column(Column::initial(s(82.0)).at_least(s(70.0)).clip(true))
            .column(Column::initial(s(36.0)).at_least(s(30.0)).clip(true))
            .column(Column::exact(s(24.0)))
            .column(Column::initial(s(112.0)).at_least(s(80.0)).clip(true))
            .column(Column::initial(s(78.0)).at_least(s(64.0)).clip(true))
            .column(Column::initial(s(42.0)).at_least(s(34.0)).clip(true))
            .column(Column::initial(s(96.0)).at_least(s(64.0)).clip(true))
            .column(Column::remainder().at_least(s(120.0)).clip(true));

        table
            .header(s(22.0), |mut header| {
                let columns: [(&str, Option<DxSortColumn>); 12] = [
                    ("Age", Some(DxSortColumn::Age)),
                    ("Band", Some(DxSortColumn::Band)),
                    ("Freq", Some(DxSortColumn::Frequency)),
                    ("Mode", Some(DxSortColumn::Mode)),
                    ("DX", Some(DxSortColumn::Dx)),
                    ("Cont", Some(DxSortColumn::Cont)),
                    ("Flag", None),
                    ("Entity", Some(DxSortColumn::Entity)),
                    ("de", Some(DxSortColumn::Spotter)),
                    ("de Cont", Some(DxSortColumn::SpotterCont)),
                    ("Special", Some(DxSortColumn::Special)),
                    ("Message", Some(DxSortColumn::Message)),
                ];
                for (label, column) in columns {
                    header.col(|ui| {
                        if let Some(target) = sort_header(ui, label, column, sort) {
                            sort_clicked = Some(target);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(s(20.0), indices.len(), |mut row| {
                    let spot = &spots[indices[row.index()]];
                    row.col(|ui| {
                        ui.label(
                            RichText::new(format_age_minutes(spot, now_unix))
                                .monospace()
                                .small()
                                .color(theme::text_dim()),
                        );
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(spot_band(spot)).small());
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(format_freq_mhz(spot)).monospace().small());
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(spot_mode_label(spot)).small());
                    });
                    row.col(|ui| {
                        ui.label(
                            RichText::new(&spot.spotted)
                                .monospace()
                                .strong()
                                .color(theme::freq_cyan()),
                        );
                    });
                    row.col(|ui| {
                        ui.label(
                            RichText::new(&spot.continent)
                                .small()
                                .color(theme::text_dim()),
                        );
                    });
                    row.col(|ui| {
                        if let Some(code) = spot.country_code() {
                            let (rect, _) = ui.allocate_exact_size(
                                egui::vec2(
                                    s(crate::flags::FLAG_DRAW_W),
                                    s(crate::flags::FLAG_DRAW_H),
                                ),
                                egui::Sense::hover(),
                            );
                            if !app.flags.paint(ui.painter(), rect, &code) {
                                ui.painter().text(
                                    rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    code,
                                    egui::FontId::monospace(s(8.0)),
                                    theme::text_dim(),
                                );
                            }
                        }
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&spot.entity).small().color(theme::text()),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&spot.spotter)
                                    .monospace()
                                    .small()
                                    .color(theme::text_dim()),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        ui.label(
                            RichText::new(&spot.spotter_continent)
                                .small()
                                .color(theme::text_dim()),
                        );
                    });
                    row.col(|ui| {
                        let special = special_summary(spot);
                        if !special.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(special).small().color(theme::warn_amber()),
                                )
                                .truncate(),
                            );
                        }
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&spot.message)
                                    .small()
                                    .color(theme::text_dim()),
                            )
                            .truncate(),
                        );
                    });

                    let response = row.response();
                    if response.clicked() {
                        tune_request = Some((
                            spot.frequency_hz,
                            spot.spotted.clone(),
                            spot_radio_mode(spot),
                        ));
                    }
                    response.on_hover_text(format!(
                        "Click to tune to {} • {} de {} • {}",
                        scu_cat::format_hz(spot.frequency_hz),
                        spot.spotted,
                        spot.spotter,
                        if spot.message.is_empty() {
                            "no comment"
                        } else {
                            spot.message.as_str()
                        }
                    ));
                });
            });

        if indices.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("No spots match the current filters.").color(theme::text_dim()));
        }
    }

    app.dx_region_filter = region;
    app.dx_mode_filter = mode;
    app.dx_band_filter = band;
    if let Some(column) = sort_clicked {
        if app.dx_sort.column == column {
            app.dx_sort.descending = !app.dx_sort.descending;
        } else {
            app.dx_sort = DxSort {
                column,
                descending: false,
            };
        }
    } else {
        app.dx_sort = sort;
    }

    if let Some((hz, call, mode)) = tune_request {
        app.tune_to_dx_spot(hz, &call, mode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(spotted: &str, band: &str, frequency_hz: u64, mode: &str, submode: &str) -> DxSpot {
        DxSpot {
            spotted: spotted.into(),
            spotter: "W1AW".into(),
            frequency_hz,
            message: "test".into(),
            source: "DXFUN".into(),
            band: band.into(),
            mode: mode.into(),
            submode: submode.into(),
            when_unix: Some(1_000),
            entity: "Testland".into(),
            continent: "EU".into(),
            spotter_continent: "NA".into(),
            flag: "🇦🇹".into(),
            dxcc_id: "1".into(),
            pota_ref: String::new(),
            sota_ref: String::new(),
            iota_ref: String::new(),
            wwff_ref: String::new(),
            is_contest: false,
            contest_name: String::new(),
        }
    }

    #[test]
    fn mode_filter_maps_cw_digital_ssb() {
        let cw = spot("A", "20m", 14_025_000, "cw", "CW");
        let digi = spot("B", "20m", 14_074_000, "digi", "FT8");
        let ssb = spot("C", "20m", 14_250_000, "phone", "USB");
        assert!(matches_mode(&cw, DxModeFilter::Cw));
        assert!(!matches_mode(&cw, DxModeFilter::Ssb));
        assert!(matches_mode(&digi, DxModeFilter::Digital));
        assert!(matches_mode(&ssb, DxModeFilter::Ssb));
        assert!(matches_mode(&ssb, DxModeFilter::All));

        // Fallback when the cache omits the category.
        let fallback = spot("D", "20m", 14_074_000, "", "FT8");
        assert!(matches_mode(&fallback, DxModeFilter::Digital));
    }

    #[test]
    fn radio_mode_follows_cluster_mode_and_submode() {
        let usb = spot("A", "20m", 14_250_000, "phone", "USB");
        let lsb = spot("B", "40m", 7_100_000, "phone", "LSB");
        let phone_no_sub = spot("C", "20m", 14_250_000, "phone", "");
        let phone_no_sub_low = spot("D", "40m", 7_100_000, "phone", "");
        let cw = spot("E", "20m", 14_025_000, "cw", "CW");
        let ft8 = spot("F", "20m", 14_074_000, "digi", "FT8");
        assert_eq!(spot_radio_mode(&usb), Some(scu_cat::Mode::Usb));
        assert_eq!(spot_radio_mode(&lsb), Some(scu_cat::Mode::Lsb));
        assert_eq!(spot_radio_mode(&phone_no_sub), Some(scu_cat::Mode::Usb));
        assert_eq!(spot_radio_mode(&phone_no_sub_low), Some(scu_cat::Mode::Lsb));
        assert_eq!(spot_radio_mode(&cw), Some(scu_cat::Mode::CwU));
        assert_eq!(spot_radio_mode(&ft8), Some(scu_cat::Mode::DataU));

        let mut unknown = spot("G", "20m", 14_250_000, "", "");
        assert_eq!(spot_radio_mode(&unknown), None);
        unknown.submode = "RTTY".into();
        assert_eq!(spot_radio_mode(&unknown), Some(scu_cat::Mode::RttyL));
    }

    #[test]
    fn region_filter_matches_spotter_continent() {
        let mut s = spot("A", "20m", 14_250_000, "phone", "USB");
        s.spotter_continent = "EU".into();
        assert!(matches_region(&s, DxRegionFilter::World));
        assert!(matches_region(&s, DxRegionFilter::Eu));
        assert!(!matches_region(&s, DxRegionFilter::Na));
        s.spotter_continent = "na".into();
        assert!(matches_region(&s, DxRegionFilter::Na));
    }

    #[test]
    fn band_filter_and_fallback() {
        let s = spot("A", "20m", 14_250_000, "phone", "USB");
        assert_eq!(spot_band(&s), "20m");
        assert!(matches_band(&s, None));
        assert!(matches_band(&s, Some("20m")));
        assert!(!matches_band(&s, Some("40m")));

        let mut no_band = spot("B", "", 7_100_000, "phone", "LSB");
        assert_eq!(spot_band(&no_band), "40m");
        no_band.frequency_hz = 145_500_000;
        assert_eq!(spot_band(&no_band), "2m");
    }

    #[test]
    fn band_options_include_standard_and_present_extras() {
        let spots = vec![
            spot("A", "20m", 14_250_000, "phone", "USB"),
            spot("B", "2m", 145_500_000, "phone", "FM"),
        ];
        let options = band_options(&spots);
        assert!(options.contains(&"20m".to_string()));
        assert!(options.contains(&"160m".to_string()));
        assert!(options.contains(&"2m".to_string()));
        assert!(!options.contains(&"70cm".to_string()));
    }

    #[test]
    fn age_filter_uses_unix_timestamp() {
        let s = spot("A", "20m", 14_250_000, "phone", "USB");
        assert!(matches_age(&s, 60, 1_000 + 3_600));
        assert!(!matches_age(&s, 60, 1_000 + 3_601));
        assert!(matches_age(&s, 0, 999_999));
    }

    #[test]
    fn sorts_by_frequency_and_descending() {
        let spots = vec![
            spot("A", "20m", 14_250_000, "phone", "USB"),
            spot("B", "40m", 7_100_000, "phone", "LSB"),
            spot("C", "20m", 14_074_000, "digi", "FT8"),
        ];
        let mut indices = vec![0, 1, 2];
        sort_indices(
            &spots,
            &mut indices,
            DxSort {
                column: DxSortColumn::Frequency,
                descending: false,
            },
            1_000,
        );
        assert_eq!(indices, vec![1, 2, 0]);

        sort_indices(
            &spots,
            &mut indices,
            DxSort {
                column: DxSortColumn::Frequency,
                descending: true,
            },
            1_000,
        );
        assert_eq!(indices, vec![0, 2, 1]);
    }

    #[test]
    fn utc_and_age_formatting() {
        assert_eq!(format_utc_hhmm(0), "00:00Z");
        assert_eq!(format_utc_hhmm(15 * 3600 + 13 * 60 + 59), "15:13Z");
        let s = spot("A", "20m", 14_250_000, "phone", "USB");
        assert_eq!(format_age_minutes(&s, 1_000 + 125), "2");
        assert_eq!(format_freq_mhz(&s), "14.250");
    }
}

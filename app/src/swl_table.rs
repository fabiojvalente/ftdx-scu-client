//! Shortwave (SWL) broadcast table view.
//!
//! Lists the broadcast stations from the EiBi schedule that are on air at the
//! current UTC time, with band, language and text filters. Clicking a row
//! tunes the radio to the station frequency in AM mode.

use std::cmp::Ordering;
use std::collections::HashMap;

use eframe::egui::{self, RichText};
use egui_extras::{Column, TableBuilder};
use scu_swl::{SwStation, SW_BANDS};

use super::ScuApp;
use crate::theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SwlSortColumn {
    Band,
    #[default]
    Frequency,
    Station,
    Time,
    Language,
    Country,
    Target,
    Days,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SwlSort {
    pub column: SwlSortColumn,
    pub descending: bool,
}

fn band_rank(band: &str) -> usize {
    SW_BANDS
        .iter()
        .position(|(label, _, _)| *label == band)
        .unwrap_or(SW_BANDS.len())
}

fn band_index(band: &str) -> usize {
    band_rank(band).min(SW_BANDS.len())
}

fn compare_stations(a: &SwStation, b: &SwStation, column: SwlSortColumn) -> Ordering {
    let ci = |left: &str, right: &str| {
        left.to_uppercase()
            .cmp(&right.to_uppercase())
            .then_with(|| left.cmp(right))
    };
    match column {
        SwlSortColumn::Band => band_rank(a.band())
            .cmp(&band_rank(b.band()))
            .then_with(|| a.frequency_hz.cmp(&b.frequency_hz)),
        SwlSortColumn::Frequency => a.frequency_hz.cmp(&b.frequency_hz),
        SwlSortColumn::Station => ci(&a.station, &b.station),
        SwlSortColumn::Time => a
            .start_min
            .cmp(&b.start_min)
            .then_with(|| a.end_min.cmp(&b.end_min)),
        SwlSortColumn::Language => ci(&a.language_label(), &b.language_label()),
        SwlSortColumn::Country => ci(a.country_label(), b.country_label()),
        SwlSortColumn::Target => ci(&a.target_label(), &b.target_label()),
        SwlSortColumn::Days => ci(&a.days_label, &b.days_label),
    }
}

fn sort_indices(stations: &[SwStation], indices: &mut [usize], sort: SwlSort) {
    indices.sort_by(|&a, &b| {
        let order = compare_stations(&stations[a], &stations[b], sort.column);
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
    column: SwlSortColumn,
    sort: SwlSort,
) -> Option<SwlSortColumn> {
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

fn format_utc_hhmm(unix_secs: u64) -> String {
    let secs = unix_secs % 86_400;
    format!("{:02}:{:02}Z", secs / 3600, (secs % 3600) / 60)
}

fn format_minutes(minutes: u16) -> String {
    let minutes = minutes.min(1440);
    if minutes == 1440 {
        return "24:00".to_string();
    }
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

fn format_window(station: &SwStation) -> String {
    format!(
        "{}-{}",
        format_minutes(station.start_min),
        format_minutes(station.end_min)
    )
}

/// Frequency in kHz without a trailing `.0` for whole-kilohertz channels.
fn format_khz(station: &SwStation) -> String {
    if station.frequency_hz.is_multiple_of(1000) {
        format!("{}", station.frequency_hz / 1000)
    } else {
        format!("{:.1}", station.frequency_khz())
    }
}

fn matches_search(station: &SwStation, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    station.station.to_lowercase().contains(needle)
        || station.country_label().to_lowercase().contains(needle)
        || station.target_label().to_lowercase().contains(needle)
        || station.language_label().to_lowercase().contains(needle)
        || station.band().to_lowercase().contains(needle)
}

pub(super) fn ui(app: &mut ScuApp, ui: &mut egui::Ui, scale: f32) {
    let scale = scale.clamp(0.5, 2.5);
    let s = |value: f32| value * scale;
    let now_unix = scu_swl::unix_now();
    let mut band = app.swl_band_filter.clone();
    let mut language = app.swl_language_filter.clone();
    let mut search = app.swl_search.clone();
    let sort = app.swl_sort;
    let mut sort_clicked: Option<SwlSortColumn> = None;
    let mut tune_request: Option<(u64, String)> = None;

    {
        let stations = app.swl.stations();

        // Header status line.
        ui.horizontal_wrapped(|ui| {
            if let Some(last) = app.swl.last_update {
                let fetched_unix = now_unix.saturating_sub(last.elapsed().as_secs());
                ui.label(
                    RichText::new(format!(
                        "{} stations on air @ {}",
                        stations
                            .iter()
                            .filter(|station| station.is_on_air_at(now_unix))
                            .count(),
                        format_utc_hhmm(fetched_unix)
                    ))
                    .color(theme::text_dim()),
                );
                if let Some(season) = app.swl.season() {
                    ui.label(
                        RichText::new(format!("EiBi {}", season.to_uppercase()))
                            .small()
                            .color(theme::text_faint()),
                    );
                }
                if let Some(config) = app.swl.active() {
                    let elapsed = last.elapsed().as_secs();
                    let remaining = config.poll_interval().as_secs().saturating_sub(elapsed);
                    let text = if remaining >= 3600 {
                        format!("Next refresh in {}h", remaining / 3600)
                    } else if remaining >= 60 {
                        format!("Next refresh in {}m", remaining / 60)
                    } else {
                        format!("Next refresh in {remaining}s")
                    };
                    ui.label(RichText::new(text).small().color(theme::text_faint()));
                }
            } else if app.swl.active().is_some() {
                ui.label(RichText::new("Loading shortwave schedule…").color(theme::text_dim()));
            } else {
                ui.label(
                    RichText::new("Shortwave schedule is not running").color(theme::warn_amber()),
                );
            }
            if let Some(error) = &app.swl.last_error {
                ui.label(RichText::new(error).small().color(theme::tx_red()));
            }
        });

        // Faceted filter data in a single pass over the on-air stations.
        let needle = search.trim().to_lowercase();
        let band_labels: Vec<&'static str> = SW_BANDS
            .iter()
            .map(|(label, _, _)| *label)
            .chain(std::iter::once("Other"))
            .collect();
        let mut band_counts = vec![0usize; band_labels.len()];
        let mut language_counts: HashMap<String, usize> = HashMap::new();
        let mut indices: Vec<usize> = Vec::new();
        for (index, station) in stations.iter().enumerate() {
            if !station.is_on_air_at(now_unix) {
                continue;
            }
            let search_ok = matches_search(station, &needle);
            let language_ok = language
                .as_deref()
                .is_none_or(|selected| station.language_label() == selected);
            let band_ok = band
                .as_deref()
                .is_none_or(|selected| station.band() == selected);
            if search_ok && language_ok {
                band_counts[band_index(station.band())] += 1;
            }
            if search_ok && band_ok {
                *language_counts.entry(station.language_label()).or_insert(0) += 1;
            }
            if search_ok && language_ok && band_ok {
                indices.push(index);
            }
        }
        let mut language_options: Vec<(String, usize)> = language_counts.into_iter().collect();
        language_options.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let total_on_air: usize = stations
            .iter()
            .filter(|station| station.is_on_air_at(now_unix))
            .count();

        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Band:").small().color(theme::text_faint()));
            let all_count: usize = band_counts.iter().sum();
            if ui
                .selectable_label(
                    band.is_none(),
                    RichText::new(format!("All {all_count}")).small(),
                )
                .clicked()
            {
                band = None;
            }
            for (label, count) in band_labels.iter().zip(band_counts.iter()) {
                if *count == 0 && band.as_deref() != Some(*label) {
                    continue;
                }
                if ui
                    .selectable_label(
                        band.as_deref() == Some(*label),
                        RichText::new(format!("{label} {count}")).small(),
                    )
                    .clicked()
                {
                    band = Some((*label).to_string());
                }
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Language:")
                    .small()
                    .color(theme::text_faint()),
            );
            let selected_text = language
                .as_deref()
                .map(str::to_string)
                .unwrap_or_else(|| "All".to_string());
            egui::ComboBox::from_id_salt("swl-language-filter")
                .selected_text(RichText::new(selected_text).small())
                .width(s(180.0))
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(language.is_none(), format!("All ({total_on_air})"))
                        .clicked()
                    {
                        language = None;
                    }
                    for (name, count) in &language_options {
                        let selected = language.as_deref() == Some(name.as_str());
                        if ui
                            .selectable_label(selected, format!("{name} ({count})"))
                            .clicked()
                        {
                            language = Some(name.clone());
                        }
                    }
                });
            ui.label(RichText::new("Search:").small().color(theme::text_faint()));
            ui.add(
                egui::TextEdit::singleline(&mut search)
                    .desired_width(s(180.0))
                    .hint_text("station, country, language…"),
            );
        });

        sort_indices(stations, &mut indices, sort);

        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Showing {} of {total_on_air} stations on air ({} in schedule)",
                    indices.len(),
                    stations.len()
                ))
                .small()
                .color(theme::text_faint()),
            );
            ui.label(
                RichText::new("Click a row to tune in AM")
                    .small()
                    .color(theme::text_faint()),
            );
        });

        let table_height = (ui.available_height() - s(4.0)).max(s(80.0));
        let table = TableBuilder::new(ui)
            .id_salt("swl-table")
            .striped(true)
            .resizable(false)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .max_scroll_height(table_height)
            .column(Column::initial(s(42.0)).at_least(s(34.0)).clip(true))
            .column(Column::initial(s(62.0)).at_least(s(52.0)).clip(true))
            .column(Column::initial(s(205.0)).at_least(s(130.0)).clip(true))
            .column(Column::initial(s(86.0)).at_least(s(74.0)).clip(true))
            .column(Column::initial(s(112.0)).at_least(s(80.0)).clip(true))
            .column(Column::initial(s(120.0)).at_least(s(84.0)).clip(true))
            .column(Column::initial(s(112.0)).at_least(s(76.0)).clip(true))
            .column(Column::remainder().at_least(s(60.0)).clip(true));

        table
            .header(s(22.0), |mut header| {
                let columns: [(&str, SwlSortColumn); 8] = [
                    ("Band", SwlSortColumn::Band),
                    ("kHz", SwlSortColumn::Frequency),
                    ("Station", SwlSortColumn::Station),
                    ("UTC", SwlSortColumn::Time),
                    ("Language", SwlSortColumn::Language),
                    ("Country", SwlSortColumn::Country),
                    ("Target", SwlSortColumn::Target),
                    ("Days", SwlSortColumn::Days),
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
                    let station = &stations[indices[row.index()]];
                    row.col(|ui| {
                        ui.label(RichText::new(station.band()).small());
                    });
                    row.col(|ui| {
                        ui.label(
                            RichText::new(format_khz(station))
                                .monospace()
                                .small()
                                .color(theme::freq_cyan()),
                        );
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&station.station)
                                    .strong()
                                    .color(theme::text()),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(format_window(station)).monospace().small());
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(station.language_label())
                                    .small()
                                    .color(theme::text()),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(station.country_label())
                                    .small()
                                    .color(theme::text_dim()),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(station.target_label())
                                    .small()
                                    .color(theme::text_dim()),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(&station.days_label)
                                    .small()
                                    .color(theme::text_dim()),
                            )
                            .truncate(),
                        );
                    });

                    let response = row.response();
                    if response.clicked() {
                        tune_request = Some((station.frequency_hz, station.station.clone()));
                    }
                    let site = if station.site.is_empty() {
                        String::new()
                    } else {
                        format!(" • site {}", station.site)
                    };
                    response.on_hover_text(format!(
                        "Click to tune to {} kHz • {} • {} • {}{} • {} UTC",
                        format_khz(station),
                        station.station,
                        station.language_label(),
                        station.country_label(),
                        site,
                        format_window(station),
                    ));
                });
            });

        if indices.is_empty() {
            ui.add_space(8.0);
            ui.label(
                RichText::new("No stations match the current filters.").color(theme::text_dim()),
            );
        }
    }

    app.swl_band_filter = band;
    app.swl_language_filter = language;
    app.swl_search = search;
    if let Some(column) = sort_clicked {
        if app.swl_sort.column == column {
            app.swl_sort.descending = !app.swl_sort.descending;
        } else {
            app.swl_sort = SwlSort {
                column,
                descending: false,
            };
        }
    } else {
        app.swl_sort = sort;
    }

    if let Some((hz, station)) = tune_request {
        app.tune_to_swl(hz, &station);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn station(name: &str, hz: u64, start: u16, end: u16) -> SwStation {
        SwStation {
            frequency_hz: hz,
            start_min: start,
            end_min: end,
            days_mask: 0b0111_1111,
            days_label: "Daily".into(),
            country: "USA".into(),
            station: name.into(),
            language: "E".into(),
            target: "NAm".into(),
            site: String::new(),
            valid_from: None,
            valid_to: None,
        }
    }

    #[test]
    fn sorts_by_frequency_and_band() {
        let stations = vec![
            station("A", 9_580_000, 0, 1440),
            station("B", 6_070_000, 0, 1440),
            station("C", 15_420_000, 0, 1440),
        ];
        let mut indices = vec![0, 1, 2];
        sort_indices(
            &stations,
            &mut indices,
            SwlSort {
                column: SwlSortColumn::Frequency,
                descending: false,
            },
        );
        assert_eq!(indices, vec![1, 0, 2]);
        sort_indices(
            &stations,
            &mut indices,
            SwlSort {
                column: SwlSortColumn::Frequency,
                descending: true,
            },
        );
        assert_eq!(indices, vec![2, 0, 1]);
    }

    #[test]
    fn formats_frequencies_and_windows() {
        let whole = station("A", 9_580_000, 5 * 60, 7 * 60);
        assert_eq!(format_khz(&whole), "9580");
        assert_eq!(format_window(&whole), "05:00-07:00");
        let fractional = station("B", 10_959_700, 22 * 60, 1440);
        assert_eq!(format_khz(&fractional), "10959.7");
        assert_eq!(format_window(&fractional), "22:00-24:00");
    }

    #[test]
    fn search_matches_station_country_and_language() {
        let s = station("BBC World Service", 15_420_000, 0, 1440);
        assert!(matches_search(&s, "bbc"));
        assert!(matches_search(&s, "united"));
        assert!(matches_search(&s, "english"));
        assert!(!matches_search(&s, "mars"));
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(format_utc_hhmm(0), "00:00Z");
        assert_eq!(format_utc_hhmm(15 * 3600 + 13 * 60 + 59), "15:13Z");
    }
}

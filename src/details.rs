//! The Details screen: which cards each tab shows, the filter, and how cards share the columns.

use super::*;

/// The Details tabs, in display order. The tab bar and the number keys follow this table.
pub(crate) const TABS: [(DetailTab, &str); 4] = [
    (DetailTab::Overview, "Overview"),
    (DetailTab::Processor, "Processor"),
    (DetailTab::GraphicsMemory, "Graphics & Memory"),
    (DetailTab::Sensors, "Sensors"),
];

/// Hands the tab table to the window.
pub(crate) fn bind_tabs(ui: &AppWindow) {
    let tabs: Vec<TabS> = TABS
        .iter()
        .map(|&(tab, label)| TabS {
            tab,
            label: label.into(),
        })
        .collect();
    ui.global::<ShellState>()
        .set_tabs(ModelRc::new(VecModel::from(tabs)));
}

fn tab_of(section: SectionId) -> DetailTab {
    match section {
        SectionId::System | SectionId::Mainboard | SectionId::Storage | SectionId::Firmware => {
            DetailTab::Overview
        }
        SectionId::Processor => DetailTab::Processor,
        SectionId::Graphics | SectionId::Memory => DetailTab::GraphicsMemory,
        SectionId::Sensors => DetailTab::Sensors,
    }
}

/// One card on the Details screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CardId {
    Section(SectionId),
    MemoryModules,
    LiveCpu,
    LiveGpu,
    Sensors(SensorCategory),
}

impl CardId {
    /// Every card. The position is the number that stands for the card in the window.
    const ALL: [CardId; 15] = [
        CardId::Section(SectionId::System),
        CardId::Section(SectionId::Processor),
        CardId::Section(SectionId::Mainboard),
        CardId::Section(SectionId::Graphics),
        CardId::Section(SectionId::Memory),
        CardId::Section(SectionId::Storage),
        CardId::Section(SectionId::Sensors),
        CardId::Section(SectionId::Firmware),
        CardId::MemoryModules,
        CardId::LiveCpu,
        CardId::LiveGpu,
        CardId::Sensors(SensorCategory::Cpu),
        CardId::Sensors(SensorCategory::Gpu),
        CardId::Sensors(SensorCategory::Fans),
        CardId::Sensors(SensorCategory::Other),
    ];

    fn number(self) -> i32 {
        Self::ALL
            .iter()
            .position(|c| *c == self)
            .map_or(-1, |i| i as i32)
    }

    pub(crate) fn from_number(number: i32) -> Option<Self> {
        Self::ALL.get(usize::try_from(number).ok()?).copied()
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            CardId::Section(section) => section.title(),
            CardId::MemoryModules => "Memory modules",
            CardId::LiveCpu => "Live CPU",
            CardId::LiveGpu => "Live GPU",
            CardId::Sensors(category) => category.title(),
        }
    }
}

type Card<R> = (CardId, Vec<R>);

/// The Sensors section, one card per category.
fn sensor_cards(rows: &[InfoRow]) -> Vec<Card<InfoRow>> {
    SensorCategory::ALL
        .into_iter()
        .map(|category| {
            let of_category = |r: &&InfoRow| r.tag == RowTag::Sensor(category);
            let rows = rows.iter().filter(of_category).cloned().collect();
            (CardId::Sensors(category), rows)
        })
        .collect()
}

fn live_row(label: &str, value: Option<String>) -> InfoRow {
    InfoRow::new(label, value.unwrap_or_else(|| "—".into()))
}

fn live_cpu_rows(snap: &TelemetrySnapshot) -> Vec<InfoRow> {
    let live = &snap.live;
    vec![
        live_row("Load", snap.cpu_load.map(|v| format!("{v:.0} %"))),
        live_row("Average clock", Some(format!("{:.2} GHz", snap.avg_ghz))),
        live_row("Peak core clock", Some(format!("{:.2} GHz", snap.max_ghz))),
        live_row("Temperature", live.cpu_temp.map(fmt_temp)),
        live_row("Package power", live.cpu_power.map(|v| format!("{v:.1} W"))),
        live_row("Core voltage", live.cpu_volt.map(|v| format!("{v:.3} V"))),
        live_row("Fan", live.cpu_fan.map(|v| format!("{v:.0} RPM"))),
        live_row("Processes", snap.processes.map(|p| p.to_string())),
    ]
}

fn live_gpu_rows(live: &LiveSensors) -> Vec<InfoRow> {
    let vram = live.gpu_vram_mb.map(|used| match live.gpu_vram_total_mb {
        Some(total) => format!("{used:.0} / {total:.0} MB"),
        None => format!("{used:.0} MB"),
    });
    vec![
        live_row("Load", live.gpu_load.map(|v| format!("{v:.0} %"))),
        live_row("Temperature", live.gpu_temp.map(fmt_temp)),
        live_row("Core clock", live.gpu_clock.map(|v| format!("{v:.0} MHz"))),
        live_row("Power", live.gpu_power.map(|v| format!("{v:.1} W"))),
        live_row("VRAM", vram),
        live_row("Fan", live.gpu_fan.map(|v| format!("{v:.0} RPM"))),
    ]
}

/// Every card of a tab, in display order. Cards may be empty.
fn cards_of(snap: &TelemetrySnapshot, tab: DetailTab) -> Vec<Card<InfoRow>> {
    let mut cards = Vec::new();
    for s in snap.sections.iter().filter(|s| tab_of(s.id) == tab) {
        match s.id {
            SectionId::Sensors => cards.extend(sensor_cards(&s.rows)),
            SectionId::Memory => {
                let (modules, summary) = s
                    .rows
                    .iter()
                    .cloned()
                    .partition(|r| r.tag == RowTag::MemoryModule);
                cards.push((CardId::Section(s.id), summary));
                cards.push((CardId::MemoryModules, modules));
            }
            id => cards.push((CardId::Section(id), s.rows.clone())),
        }
    }
    match tab {
        DetailTab::Processor => cards.push((CardId::LiveCpu, live_cpu_rows(snap))),
        DetailTab::GraphicsMemory => cards.push((CardId::LiveGpu, live_gpu_rows(&snap.live))),
        DetailTab::Overview | DetailTab::Sensors => {}
    }
    cards
}

/// Keeps the rows that contain `query` (lowercase); a match in the title keeps the whole card.
/// Cards without rows are dropped.
fn filter_cards(cards: Vec<Card<InfoRow>>, query: &str) -> Vec<Card<InfoRow>> {
    let contains = |s: &str| s.to_lowercase().contains(query);
    cards
        .into_iter()
        .map(|(id, mut rows)| {
            if !contains(id.title()) {
                rows.retain(|r| contains(&r.label) || contains(&r.val));
            }
            (id, rows)
        })
        .filter(|(_, rows)| !rows.is_empty())
        .collect()
}

/// Which column each card sits in. A card keeps its column while the tab and filter stay the
/// same, so a sensor row appearing does not shuffle cards between columns.
#[derive(Default)]
pub(crate) struct DetailColumns {
    /// The (tab, filter) the assignment belongs to; a change starts a fresh layout.
    key: (DetailTab, String),
    column_of: HashMap<CardId, usize>,
}

/// A card's height in the column balance: its rows plus room for the heading.
fn card_weight<R>(rows: &[R]) -> usize {
    rows.len() + 2
}

/// Splits cards over three columns, keeping already placed cards where they are and putting new
/// ones (largest first) into the lightest column. Each column keeps the cards' own order.
fn layout_columns<R>(
    columns: &mut DetailColumns,
    key: (DetailTab, String),
    cards: Vec<Card<R>>,
) -> [Vec<Card<R>>; 3] {
    if columns.key != key {
        columns.key = key;
        columns.column_of.clear();
    }
    let mut weight = [0usize; 3];
    let mut unplaced = Vec::new();
    for (id, rows) in &cards {
        match columns.column_of.get(id) {
            Some(&col) => weight[col] += card_weight(rows),
            None => unplaced.push((*id, card_weight(rows))),
        }
    }
    unplaced.sort_by_key(|(_, w)| std::cmp::Reverse(*w));
    for (id, w) in unplaced {
        let col = (0..3).min_by_key(|&i| weight[i]).unwrap_or(0);
        weight[col] += w;
        columns.column_of.insert(id, col);
    }
    let mut out = [Vec::new(), Vec::new(), Vec::new()];
    for (id, rows) in cards {
        out[columns.column_of.get(&id).copied().unwrap_or(0)].push((id, rows));
    }
    out
}

fn sync_cards(model: &Rc<VecModel<SectionS>>, new: Vec<Card<RowS>>) {
    let same_shape = model.row_count() == new.len()
        && new.iter().enumerate().all(|(i, (id, rows))| {
            model
                .row_data(i)
                .is_some_and(|s| s.id == id.number() && s.rows.row_count() == rows.len())
        });
    if same_shape {
        for (i, (_, rows)) in new.into_iter().enumerate() {
            let Some(s) = model.row_data(i) else { continue };
            if let Some(m) = s.rows.as_any().downcast_ref::<VecModel<RowS>>() {
                for (j, r) in rows.into_iter().enumerate() {
                    if m.row_data(j).as_ref() != Some(&r) {
                        m.set_row_data(j, r);
                    }
                }
            }
        }
    } else {
        let v: Vec<SectionS> = new
            .into_iter()
            .map(|(id, rows)| SectionS {
                id: id.number(),
                title: id.title().into(),
                rows: ModelRc::new(VecModel::from(rows)),
            })
            .collect();
        model.set_vec(v);
    }
}

pub(crate) fn apply_details(st: &mut UiState) {
    let query = st.query.trim().to_lowercase();
    let cards = filter_cards(cards_of(&st.snap, st.tab), &query);
    st.shown = cards
        .iter()
        .map(|(id, rows)| (*id, section_text(id.title(), rows)))
        .collect();
    let rows_for_ui = |rows: Vec<InfoRow>| {
        rows.iter()
            .map(|r| RowS {
                label: r.label.as_str().into(),
                val: r.val.as_str().into(),
            })
            .collect()
    };
    let cards = cards
        .into_iter()
        .map(|(id, rows)| (id, rows_for_ui(rows)))
        .collect();
    let [a, b, c] = layout_columns(&mut st.detail_columns, (st.tab, query), cards);
    sync_cards(&st.models.left, a);
    sync_cards(&st.models.right, b);
    sync_cards(&st.models.third, c);

    let heroes: Vec<HeroS> = st
        .snap
        .hero_sensors
        .iter()
        .map(|h| HeroS {
            title: h.title.into(),
            value: h.display_val.as_str().into(),
            ratio: h.ratio,
            hot: h.is_hot,
        })
        .collect();
    sync_rows(&st.models.heroes, heroes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap_with(id: SectionId, rows: Vec<InfoRow>) -> TelemetrySnapshot {
        TelemetrySnapshot {
            sections: vec![Arc::new(InfoSection { id, rows })],
            ..Default::default()
        }
    }

    fn shape(cards: &[Card<InfoRow>]) -> Vec<(CardId, Vec<&str>)> {
        cards
            .iter()
            .map(|(id, rows)| (*id, rows.iter().map(|r| r.val.as_str()).collect()))
            .collect()
    }

    fn filler(n: usize) -> Vec<u8> {
        vec![0; n]
    }

    fn ids<R>(columns: &[Vec<Card<R>>; 3]) -> [Vec<CardId>; 3] {
        columns
            .each_ref()
            .map(|c| c.iter().map(|(id, _)| *id).collect())
    }

    #[test]
    fn card_numbers_are_unique_and_reversible() {
        for section in SectionId::ALL {
            assert!(CardId::Section(section).number() >= 0, "{section:?}");
        }
        for category in SensorCategory::ALL {
            assert!(CardId::Sensors(category).number() >= 0, "{category:?}");
        }
        for card in CardId::ALL {
            assert_eq!(CardId::from_number(card.number()), Some(card));
        }
        assert_eq!(CardId::from_number(-1), None);
        assert_eq!(CardId::from_number(CardId::ALL.len() as i32), None);
    }

    #[test]
    fn every_section_is_on_a_listed_tab() {
        for section in SectionId::ALL {
            assert!(TABS.iter().any(|(tab, _)| *tab == tab_of(section)));
        }
    }

    #[test]
    fn sensors_are_grouped_by_category_not_by_label() {
        // These labels would mislead any matching on their text.
        let rows = vec![
            InfoRow::sensor(SensorCategory::Other, "CPUZ Fanxiang SSD temp", "drive"),
            InfoRow::sensor(SensorCategory::Cpu, "Package", "cpu"),
            InfoRow::sensor(SensorCategory::Fans, "Pump", "fan"),
        ];
        let snap = snap_with(SectionId::Sensors, rows);
        let cards = filter_cards(cards_of(&snap, DetailTab::Sensors), "");
        assert_eq!(
            shape(&cards),
            [
                (CardId::Sensors(SensorCategory::Cpu), vec!["cpu"]),
                (CardId::Sensors(SensorCategory::Fans), vec!["fan"]),
                (CardId::Sensors(SensorCategory::Other), vec!["drive"]),
            ]
        );
    }

    #[test]
    fn memory_modules_get_their_own_card() {
        let module = |label, val| InfoRow::tagged(RowTag::MemoryModule, label, val);
        let rows = vec![
            InfoRow::new("Modules", "2"),
            module("Module 1", "16 GB"),
            module("", "Maker"),
        ];
        let snap = snap_with(SectionId::Memory, rows);
        let cards = cards_of(&snap, DetailTab::GraphicsMemory);
        assert_eq!(
            shape(&cards)[..2],
            [
                (CardId::Section(SectionId::Memory), vec!["2"]),
                (CardId::MemoryModules, vec!["16 GB", "Maker"]),
            ]
        );
        assert_eq!(cards[2].0, CardId::LiveGpu);
        assert!(cards_of(&snap, DetailTab::Overview).is_empty());
    }

    #[test]
    fn the_filter_matches_titles_labels_and_values() {
        let cards = || {
            vec![
                (
                    CardId::Section(SectionId::System),
                    vec![InfoRow::new("Model", "X"), InfoRow::new("Windows", "11")],
                ),
                (
                    CardId::Section(SectionId::Storage),
                    vec![
                        InfoRow::new("Disk 0", "SAMSUNG"),
                        InfoRow::new("C:", "1 GB"),
                    ],
                ),
            ]
        };
        let filtered = |q| {
            let cards = filter_cards(cards(), q);
            let count = |(id, rows): &Card<InfoRow>| (*id, rows.len());
            cards.iter().map(count).collect::<Vec<_>>()
        };
        assert_eq!(filtered("").len(), 2);
        assert_eq!(
            filtered("system"),
            [(CardId::Section(SectionId::System), 2)]
        );
        assert_eq!(
            filtered("samsung"),
            [(CardId::Section(SectionId::Storage), 1)]
        );
        assert_eq!(filtered("model"), [(CardId::Section(SectionId::System), 1)]);
        assert!(filtered("nothing").is_empty());
    }

    #[test]
    fn columns_are_balanced_and_keep_the_card_order() {
        let mut columns = DetailColumns::default();
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| CardId::ALL[i]);
        let cards = vec![
            (a, filler(2)),
            (b, filler(9)),
            (c, filler(3)),
            (d, filler(4)),
        ];
        let out = layout_columns(&mut columns, Default::default(), cards);
        // Largest first: b, d, c take a column each; a joins the lightest one, before c.
        assert_eq!(ids(&out), [vec![b], vec![d], vec![a, c]]);
    }

    #[test]
    fn a_card_stays_in_its_column_until_the_tab_or_filter_changes() {
        let mut columns = DetailColumns::default();
        let [a, b, c, d] = [0, 1, 2, 3].map(|i| CardId::ALL[i]);
        let key = |q: &str| (DetailTab::Sensors, q.to_string());
        let first = vec![(a, filler(9)), (b, filler(5)), (c, filler(1))];
        let out = layout_columns(&mut columns, key(""), first);
        assert_eq!(ids(&out), [vec![a], vec![b], vec![c]]);

        // c outgrows the others and d appears: nothing moves, d goes to the lightest column.
        let grown = || {
            vec![
                (a, filler(9)),
                (b, filler(5)),
                (c, filler(30)),
                (d, filler(1)),
            ]
        };
        let out = layout_columns(&mut columns, key(""), grown());
        assert_eq!(ids(&out), [vec![a], vec![b, d], vec![c]]);

        let out = layout_columns(&mut columns, key("x"), grown());
        assert_eq!(ids(&out), [vec![c], vec![a], vec![b, d]]);
    }
}

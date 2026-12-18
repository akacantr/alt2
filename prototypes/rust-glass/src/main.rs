use rust_glass::prelude::*;

struct Alt2GlassPrototype {
    quality: f32,
    audio_only: bool,
    selected_tab: usize,
}

const TABS: [(Icon, &str); 3] = [
    (Icon::Download, "Download"),
    (Icon::Calendar, "History"),
    (Icon::Gear, "Settings"),
];

impl App for Alt2GlassPrototype {
    fn update(&mut self, ctx: &mut Context, _: &FrameInfo) {
        let screen = ctx.screen;

        // A colorful scene makes the refraction and blur visible during review.
        ctx.background().gradient(
            screen.expand(64.0),
            0.0,
            Color::rgb(0.035, 0.075, 0.16),
            Color::rgb(0.16, 0.25, 0.39),
            vec2(0.5, 0.5),
        );

        let panel = Rect::from_center_size(screen.center(), vec2(620.0, 330.0));
        Panel::new("alt2-quick-bar", panel)
            .corner(Corner::Radius(30.0))
            .padding(24.0)
            .adaptive()
            .show(ctx, |ui| {
                ui.heading("Alt2");
                ui.secondary("A Liquid Glass interface experiment");
                ui.space(14.0);
                ui.label("Paste a media URL to get started");
                ui.space(8.0);
                ui.horizontal(|ui| {
                    ui.label("https://www.youtube.com/watch?v=...");
                    if ui.prominent_button("Analyze").clicked() {
                        self.selected_tab = 0;
                    }
                });
                ui.space(16.0);
                ui.label("Video quality");
                ui.slider(&mut self.quality, 0.0..=1.0);
                ui.toggle(&mut self.audio_only, "Audio only");
                ui.space(12.0);
                ui.horizontal(|ui| {
                    ui.label("Ready to download");
                    ui.space(12.0);
                    ui.add(ProgressBar::new(0.42));
                });
            });

        TabBar::new(&mut self.selected_tab, &TABS).show_at(
            ctx,
            Id::new("alt2-navigation"),
            vec2(screen.center().x, panel.max.y + 48.0),
        );
    }
}

fn main() -> Result<(), String> {
    let options = Options {
        title: "Alt2 — Liquid Glass Prototype".into(),
        size: (900.0, 620.0),
        min_size: (760.0, 540.0),
        ..Options::default()
    };

    run(
        options,
        Alt2GlassPrototype {
            quality: 0.8,
            audio_only: false,
            selected_tab: 0,
        },
    )
}

use super::{DrumRule, DrumSurface, DrumTarget, MuPercussionLayout, MuPercussionSettings};

impl DrumTarget {
    pub(crate) const FAMILIES: [Self; 12] = [
        Self::Kick,
        Self::Snare,
        Self::Clap,
        Self::ClosedHat,
        Self::OpenHat,
        Self::Tom,
        Self::Crash,
        Self::Ride,
        Self::Stick,
        Self::Shaker,
        Self::Hand,
        Self::Other,
    ];

    pub(crate) fn family(key: u8) -> Self {
        match key {
            35 | 36 => Self::Kick,
            38 | 40 => Self::Snare,
            39 => Self::Clap,
            42 | 44 => Self::ClosedHat,
            46 => Self::OpenHat,
            41 | 43 | 45 | 47 | 48 | 50 => Self::Tom,
            49 | 52 | 55 | 57 => Self::Crash,
            51 | 53 | 59 => Self::Ride,
            37 | 56 | 58 | 75..=77 => Self::Stick,
            54 | 69 | 70 | 73 | 74 | 82 => Self::Shaker,
            60..=68 | 78 | 79 => Self::Hand,
            _ => Self::Other,
        }
    }
    pub(crate) fn label(self) -> String {
        match self {
            Self::Kick => "Kick",
            Self::Snare => "Snare",
            Self::Clap => "Claps",
            Self::ClosedHat => "Closed / pedal hats",
            Self::OpenHat => "Open hats",
            Self::Tom => "Toms",
            Self::Crash => "Crash / splash",
            Self::Ride => "Rides",
            Self::Stick => "Sticks / bells",
            Self::Shaker => "Shakers / tambourine",
            Self::Hand => "Hand drums",
            Self::Other => "Other percussion",
            Self::Midi(key) => {
                const GM: [&str; 48] = [
                    "Acoustic kick",
                    "Bass drum",
                    "Side stick",
                    "Acoustic snare",
                    "Hand clap",
                    "Electric snare",
                    "Low floor tom",
                    "Closed hi-hat",
                    "High floor tom",
                    "Pedal hi-hat",
                    "Low tom",
                    "Open hi-hat",
                    "Low-mid tom",
                    "Hi-mid tom",
                    "Crash 1",
                    "High tom",
                    "Ride 1",
                    "Chinese cymbal",
                    "Ride bell",
                    "Tambourine",
                    "Splash",
                    "Cowbell",
                    "Crash 2",
                    "Vibraslap",
                    "Ride 2",
                    "High bongo",
                    "Low bongo",
                    "Mute conga",
                    "High conga",
                    "Low conga",
                    "High timbale",
                    "Low timbale",
                    "High agogo",
                    "Low agogo",
                    "Cabasa",
                    "Maracas",
                    "Short whistle",
                    "Long whistle",
                    "Short guiro",
                    "Long guiro",
                    "Claves",
                    "High woodblock",
                    "Low woodblock",
                    "Mute cuica",
                    "Open cuica",
                    "Mute triangle",
                    "Open triangle",
                    "Shaker",
                ];
                let name = key
                    .checked_sub(35)
                    .and_then(|i| GM.get(usize::from(i)))
                    .unwrap_or(&"Percussion");
                return format!("{name} · {key}");
            }
        }
        .into()
    }
}

impl MuPercussionSettings {
    pub(crate) fn rule(&self, target: DrumTarget) -> DrumRule {
        self.instruments
            .iter()
            .find(|r| r.target == target)
            .copied()
            .unwrap_or(DrumRule {
                target,
                ..DrumRule::default()
            })
    }

    pub(crate) fn set_rule(&mut self, rule: DrumRule) {
        let rules = self.instruments.to_mut();
        let index = rules.iter().position(|r| r.target == rule.target);
        if rule.placement.is_none() && rule.surface.is_none() && rule.level == 1. {
            if let Some(i) = index {
                rules.remove(i);
            }
        } else if let Some(i) = index {
            rules[i] = rule;
        } else {
            rules.push(rule);
        }
    }

    pub(crate) fn routing(&self, key: u8) -> (MuPercussionLayout, f32, DrumSurface) {
        let family = DrumTarget::family(key);
        let bus = match family {
            DrumTarget::Kick => self.kick,
            DrumTarget::Snare | DrumTarget::Clap => self.snare,
            DrumTarget::ClosedHat | DrumTarget::OpenHat => self.hats,
            _ => self.other,
        };
        let group = self.rule(family);
        let note = self.rule(DrumTarget::Midi(key));
        let layout = note.placement.or(group.placement).unwrap_or(self.layout);
        let gain = if layout == MuPercussionLayout::Off {
            0.
        } else {
            self.brightness * bus * group.level * note.level
        };
        let surface = note.surface.or(group.surface).unwrap_or(self.surface);
        (layout, gain, surface)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::VisualSettings;

    #[test]
    fn pitch_placement_overrides_family_and_levels_round_trip() {
        let mut settings: VisualSettings =
            toml::from_str("[background.mu_percussion]\nlayout='Bands'\nsnare=0.75").unwrap();
        let kit = &mut settings.background.mu_percussion;
        assert_eq!(
            kit.routing(38),
            (MuPercussionLayout::Bands, 0.75, DrumSurface::Graphic)
        );
        kit.set_rule(DrumRule {
            target: DrumTarget::Snare,
            placement: Some(MuPercussionLayout::Corners),
            surface: Some(DrumSurface::StrikeMarks),
            level: 0.8,
        });
        kit.set_rule(DrumRule {
            target: DrumTarget::Midi(40),
            placement: Some(MuPercussionLayout::FollowLights),
            surface: Some(DrumSurface::EchoContours),
            level: 0.5,
        });
        kit.set_rule(DrumRule {
            target: DrumTarget::Clap,
            placement: Some(MuPercussionLayout::Off),
            surface: None,
            level: 1.,
        });
        let loaded: VisualSettings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        let mut kit = loaded.background.mu_percussion;
        assert_eq!(
            kit.routing(38),
            (MuPercussionLayout::Corners, 0.6, DrumSurface::StrikeMarks)
        );
        assert_eq!(
            kit.routing(40),
            (
                MuPercussionLayout::FollowLights,
                0.3,
                DrumSurface::EchoContours
            )
        );
        assert_eq!(
            kit.routing(39),
            (MuPercussionLayout::Off, 0., DrumSurface::Graphic)
        );
        assert_eq!(
            kit.routing(42),
            (MuPercussionLayout::Bands, 1., DrumSurface::Graphic)
        );
        kit.set_rule(DrumRule {
            target: DrumTarget::Midi(40),
            ..DrumRule::default()
        });
        assert_eq!(kit.routing(40), kit.routing(38));
        assert_eq!(kit.instruments.len(), 2);
        kit.set_rule(DrumRule {
            target: DrumTarget::Kick,
            surface: Some(DrumSurface::EchoContours),
            ..Default::default()
        });
        assert_eq!(kit.routing(36).2, DrumSurface::EchoContours);
    }
}

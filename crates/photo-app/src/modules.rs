//! The one table of the pipeline's modules.
//!
//! Every per-module fact the UI needs — its field in the stack, its names, how it is
//! switched, reset and described in History — comes from here. There used to be seven
//! hand-written tables of these, and they had already drifted: three modules showed as
//! "no change" in History. Adding a module is now one row.

use crate::*;

macro_rules! module_table {
    ($( $id:ident => $field:ident; )*) => {
        /// The modules that are a `Module<T>` in the stack, in pipeline order.
        pub(crate) const PIPELINE_MODULES: &[InspectorSectionId] =
            &[$(InspectorSectionId::$id),*];

        /// Each pipeline module's field name in `PhotoStack`, as serialised.
        #[cfg(test)]
        pub(crate) const PIPELINE_FIELDS: &[&str] = &[$(stringify!($field)),*];

        impl InspectorSectionId {
            /// The name on its card (`module-<field>` in `locales/`).
            pub fn title(&self) -> &'static str {
                crate::i18n::tr(match self {
                    Self::Scope => "module-scope",
                    Self::Geometry => "module-geometry",
                    $(Self::$id => concat!("module-", stringify!($field)),)*
                })
            }

            /// The name on the phone's module strip, where every letter costs width.
            pub fn short_name(&self) -> &'static str {
                crate::i18n::tr(match self {
                    Self::Scope => "module-short-scope",
                    Self::Geometry => "module-short-geometry",
                    $(Self::$id => concat!("module-short-", stringify!($field)),)*
                })
            }

            /// Whether it can be switched off. Scope and geometry cannot: there is no
            /// meaningful "off" for either.
            pub(crate) fn has_switch(self) -> bool {
                !matches!(self, Self::Scope | Self::Geometry)
            }

            /// Switch it on or off, if it has a switch. The curve's is for all four of its
            /// channels: the red, green and blue ones go on only if they do anything.
            pub(crate) fn set_on(self, stack: &mut PhotoStack, on: bool) {
                #[allow(unreachable_patterns)]
                match self {
                    Self::Scope | Self::Geometry => {}
                    Self::ToneCurve => {
                        stack.tone_curve.enabled = on;
                        stack.rgb_curves.enabled =
                            on && stack.rgb_curves.params != Default::default();
                    }
                    $(Self::$id => stack.$field.enabled = on,)*
                }
            }

            /// Whether it is contributing to the image.
            pub(crate) fn is_on(self, stack: &PhotoStack) -> bool {
                #[allow(unreachable_patterns)]
                match self {
                    Self::Scope | Self::Geometry => true,
                    Self::ToneCurve => stack.tone_curve.enabled || stack.rgb_curves.enabled,
                    $(Self::$id => stack.$field.enabled,)*
                }
            }

            /// Put it back as it is in `baseline`.
            pub(crate) fn reset(self, stack: &mut PhotoStack, baseline: &PhotoStack) {
                #[allow(unreachable_patterns)]
                match self {
                    Self::Scope => {}
                    Self::Geometry => stack.geometry = baseline.geometry,
                    Self::ToneCurve => {
                        stack.tone_curve = baseline.tone_curve.clone();
                        stack.rgb_curves = baseline.rgb_curves.clone();
                        stack.curve_domain = baseline.curve_domain;
                    }
                    $(Self::$id => stack.$field = baseline.$field.clone(),)*
                }
            }

            /// How History names a step that changed this module from `a` to `b`, or
            /// `None` if it did not change.
            pub(crate) fn describe(self, a: &PhotoStack, b: &PhotoStack) -> Option<String> {
                #[allow(unreachable_patterns)]
                let (was, is, params_changed) = match self {
                    Self::Scope | Self::Geometry => return None,
                    Self::ToneCurve => (
                        a.tone_curve.enabled || a.rgb_curves.enabled,
                        b.tone_curve.enabled || b.rgb_curves.enabled,
                        a.tone_curve.params != b.tone_curve.params
                            || a.rgb_curves.params != b.rgb_curves.params
                            || a.curve_domain != b.curve_domain,
                    ),
                    $(Self::$id => (
                        a.$field.enabled,
                        b.$field.enabled,
                        a.$field.params != b.$field.params,
                    ),)*
                };
                if was != is {
                    Some(format!("{} {}", self.title(), if is { "on" } else { "off" }))
                } else if params_changed {
                    Some(self.title().to_string())
                } else {
                    None
                }
            }
        }
    };
}

module_table! {
    Lens => lens;
    Denoise => denoise;
    WhiteBalance => white_balance;
    Exposure => exposure;
    Tonal => tonal;
    ToneCurve => tone_curve;
    Clarity => clarity;
    Dehaze => dehaze;
    ColorEq => color_eq;
    Filmic3D => filmic;
    ColorBalance => color_balance;
    Vibrance => vibrance;
    BlackWhite => black_white;
    Sharpen => sharpen;
    Vignette => vignette;
    Grain => grain;
    Local => local;
    Heal => heal;
    Look => look;
}

/// The desktop inspector's sections, top to bottom. A section's everyday modules sit open
/// in it; the deeper ones (curves, the mixer, grading…) fold into drawers inside it.
/// Grouping is display only: the pipeline order is fixed whatever the panel shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ModuleGroup {
    Light,
    Colour,
    Effects,
    Detail,
    Optics,
    Retouch,
}

impl ModuleGroup {
    pub(crate) const ALL: [Self; 6] = [
        Self::Light,
        Self::Colour,
        Self::Effects,
        Self::Detail,
        Self::Optics,
        Self::Retouch,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Colour => "Colour",
            Self::Effects => "Effects",
            Self::Detail => "Detail",
            Self::Optics => "Optics",
            Self::Retouch => "Crop & retouch",
        }
    }

    /// Whether `id` is in this section. The scope is pinned above them all, so none has it.
    pub(crate) fn holds(self, id: InspectorSectionId) -> bool {
        id != InspectorSectionId::Scope && id.group() == self
    }
}

impl InspectorSectionId {
    /// The section a module lives in.
    pub(crate) fn group(self) -> ModuleGroup {
        use InspectorSectionId as I;
        match self {
            I::Exposure | I::Tonal | I::ToneCurve | I::Filmic3D => ModuleGroup::Light,
            I::WhiteBalance
            | I::Vibrance
            | I::BlackWhite
            | I::ColorEq
            | I::ColorBalance
            | I::Look => ModuleGroup::Colour,
            I::Clarity | I::Dehaze | I::Vignette | I::Grain => ModuleGroup::Effects,
            I::Sharpen | I::Denoise => ModuleGroup::Detail,
            I::Lens => ModuleGroup::Optics,
            I::Geometry | I::Heal | I::Local => ModuleGroup::Retouch,
            // Pinned above the sections; `holds` never asks.
            I::Scope => ModuleGroup::Light,
        }
    }

    /// Whether it folds into a drawer of its own inside its section, rather than laying
    /// its controls straight into the section. The drawers are the modules most photos
    /// never need, and the ones whose controls are a tool in themselves.
    pub(crate) fn is_drawer(self) -> bool {
        use InspectorSectionId as I;
        matches!(
            self,
            I::ToneCurve
                | I::Filmic3D
                | I::ColorEq
                | I::BlackWhite
                | I::ColorBalance
                | I::Look
                | I::Geometry
                | I::Heal
                | I::Local
        )
    }
}

/// What changed between two adjacent undo states, for the History list.
pub(crate) fn describe_change(a: &PhotoStack, b: &PhotoStack) -> String {
    let mut names: Vec<String> = Vec::new();
    let (ga, gb) = (&a.geometry, &b.geometry);
    if ga.quarter_turns != gb.quarter_turns {
        names.push("rotate".into());
    }
    if ga.mirror_h != gb.mirror_h || ga.mirror_v != gb.mirror_v {
        names.push("flip".into());
    }
    if ga.straighten_deg != gb.straighten_deg {
        names.push("straighten".into());
    }
    if ga.perspective_v != gb.perspective_v || ga.perspective_h != gb.perspective_h {
        names.push("keystone".into());
    }
    if ga.crop != gb.crop {
        names.push("crop".into());
    }
    if a.working_space != b.working_space {
        names.push("colour space".into());
    }
    names.extend(PIPELINE_MODULES.iter().filter_map(|id| id.describe(a, b)));

    match names.len() {
        0 => "no change".to_string(),
        1 => names.remove(0),
        2 => names.join(" + "),
        n => format!("{n} modules"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every field of the stack is in the table (or is geometry, or rides with the tone
    /// curve). A module added to the engine without a row here fails this, rather than
    /// quietly missing from History, reset and the switches.
    #[test]
    fn every_stack_field_has_a_row() {
        let json = serde_json::to_value(PhotoStack::default()).unwrap();
        for key in json.as_object().unwrap().keys() {
            let covered = PIPELINE_FIELDS.contains(&key.as_str())
                || key == "geometry"
                || key == "curve_domain"
                || key == "rgb_curves"
                // Not modules: the space every module works in (W-09), and the version
                // of the colour math an edit is drawn with.
                || key == "working_space"
                || key == "rendering";
            assert!(covered, "PhotoStack::{key} has no row in the module table");
        }
        assert_eq!(PIPELINE_FIELDS.len(), PIPELINE_MODULES.len());
    }

    /// The curve's switch is for its red, green and blue channels too.
    #[test]
    fn the_curve_switches_all_its_channels() {
        let mut s = PhotoStack::default();
        InspectorSectionId::ToneCurve.set_on(&mut s, true);
        assert!(!s.rgb_curves.enabled, "nothing in them to switch on");
        s.rgb_curves.params.red[0].y = 0.2;
        InspectorSectionId::ToneCurve.set_on(&mut s, true);
        assert!(s.rgb_curves.enabled);
        InspectorSectionId::ToneCurve.set_on(&mut s, false);
        assert!(!InspectorSectionId::ToneCurve.is_on(&s));
    }

    /// History names a change to every module, which is what went missing before.
    #[test]
    fn history_names_a_change_to_any_module() {
        let base = PhotoStack::default();
        for &id in PIPELINE_MODULES {
            let mut on = base.clone();
            assert!(id.has_switch());
            id.set_on(&mut on, !id.is_on(&base));
            let described = describe_change(&base, &on);
            assert!(
                described.starts_with(id.title()),
                "{id:?}: switching it read as {described:?}"
            );
            let mut reset = on.clone();
            id.reset(&mut reset, &base);
            assert_eq!(reset, base, "{id:?}: reset did not restore it");
        }
    }

    /// Every module is in exactly one section, so none can be lost from the panel.
    #[test]
    fn every_module_has_one_section() {
        for &id in InspectorSectionId::all() {
            if id == InspectorSectionId::Scope {
                continue;
            }
            let sections = ModuleGroup::ALL.iter().filter(|g| g.holds(id)).count();
            assert_eq!(sections, 1, "{id:?} is in {sections} sections");
        }
    }
}

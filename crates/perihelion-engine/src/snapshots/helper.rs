//! The small window that stays over System Settings while the user gives a
//! permission: when there is one and where it goes. T3 Code's (MIT,
//! `apps/desktop/src/permissions`).

use std::path::{Path, PathBuf};

use super::{Bounds, Window};

/// Its size at no zoom, in points. It is narrower over a narrow Settings.
pub const HELPER_WIDTH: f64 = 560.;
pub const HELPER_HEIGHT: f64 = 140.;
/// System Settings' sidebar, and the room left around the helper.
const SIDEBAR: f64 = 216.;
const INSET: f64 = 16.;

/// What is known of System Settings' window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SettingsWindow {
    /// On screen at `bounds`; `front` while System Settings is the app in front.
    Open {
        bounds: Bounds,
        front: bool,
    },
    Closed,
    /// The system did not say.
    Unknown,
}

/// System Settings among its ordinary windows on screen, front to back: the
/// first one large enough to be the window with the list, not a small panel.
pub fn settings_window(windows: &[Window], front: bool) -> SettingsWindow {
    windows
        .iter()
        .find(|w| w.bounds.width >= 500. && w.bounds.height >= 350.)
        .map_or(SettingsWindow::Closed, |w| SettingsWindow::Open {
            bounds: w.bounds,
            front,
        })
}

/// The helper's place: at the foot of the list, right of the sidebar. `zoom` is
/// how much larger than usual Perihelion draws.
pub fn helper_bounds(settings: Bounds, zoom: f64) -> Bounds {
    let width = (HELPER_WIDTH * zoom).min(settings.width - SIDEBAR - INSET * 2.);
    let height = HELPER_HEIGHT * zoom;
    Bounds {
        x: (settings.x + SIDEBAR + (settings.width - SIDEBAR - width) / 2.).round(),
        y: (settings.y + settings.height - height - INSET).round(),
        width: width.round(),
        height: height.round(),
    }
}

/// The app bundle `executable` runs from, as `Name.app/Contents/MacOS/name`.
pub fn app_bundle(executable: &Path) -> Option<PathBuf> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app")
        .then(|| bundle.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f64, y: f64, width: f64, height: f64) -> Bounds {
        Bounds {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn the_helper_sits_at_the_foot_of_the_settings_list() {
        let settings = bounds(100., 50., 900., 700.);
        assert_eq!(helper_bounds(settings, 1.), bounds(378., 594., 560., 140.));
        // Narrower over a narrow window, and larger when the app is zoomed.
        let narrow = bounds(-800., 0., 600., 400.);
        assert_eq!(helper_bounds(narrow, 1.), bounds(-568., 244., 352., 140.));
        assert_eq!(helper_bounds(settings, 1.5), bounds(332., 524., 652., 210.));
    }

    #[test]
    fn only_a_large_window_is_settings() {
        let window = |width, height| Window {
            bounds: bounds(0., 0., width, height),
            ..Window::default()
        };
        assert_eq!(
            settings_window(&[window(499., 600.), window(600., 349.)], true),
            SettingsWindow::Closed
        );
        assert_eq!(
            settings_window(&[window(200., 100.), window(700., 600.)], false),
            SettingsWindow::Open {
                bounds: bounds(0., 0., 700., 600.),
                front: false
            }
        );
    }

    #[test]
    fn only_an_app_bundle_has_a_helper() {
        let bundle = |exe: &str| app_bundle(Path::new(exe));
        assert_eq!(
            bundle("/Applications/Perihelion.app/Contents/MacOS/perihelion"),
            Some("/Applications/Perihelion.app".into())
        );
        assert_eq!(bundle("/work/target/debug/perihelion"), None);
        assert_eq!(bundle("/work/x.app/Contents/Resources/perihelion"), None);
        assert_eq!(bundle("/work/x/Contents/MacOS/perihelion"), None);
    }
}

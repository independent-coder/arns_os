//! **ArnsApp** — Pure-Rust `#![no_std]` Application Lifecycle Trait & Registry for ArnsOS.
//!
//! Unifies interactive HD app registration, tick dispatch, keyboard routing (`on_key`),
//! and NIC ownership (`uses_net`) across the kernel, while providing the `ArnsApp` trait
//! for future windowed (`ArnsWM`) and modular applications.

#![no_std]

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppCategory {
    System,
    Media,
    Graphics3D,
    Productivity,
    Network,
    Game,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppAction {
    Continue,
    Exit,
    ReturnToWm,
    ReturnToExplorer,
}

/// Object-oriented lifecycle trait for modular / windowed ArnsOS applications.
pub trait ArnsApp {
    fn name(&self) -> &'static str;
    fn category(&self) -> AppCategory;
    fn uses_net(&self) -> bool {
        false
    }
    fn on_tick(&mut self) -> AppAction;
    fn on_close(&mut self) {}
}

/// Zero-overhead static descriptor for module-based interactive kernel apps.
#[derive(Clone, Copy)]
pub struct AppEntry<K: 'static = ()> {
    pub name: &'static str,
    pub category: AppCategory,
    pub is_active: fn() -> bool,
    pub update: fn(),
    pub on_key: Option<fn(K)>,
    pub uses_net: Option<fn() -> bool>,
}

impl<K: 'static> AppEntry<K> {
    pub const fn new(
        name: &'static str,
        category: AppCategory,
        is_active: fn() -> bool,
        update: fn(),
        on_key: Option<fn(K)>,
    ) -> Self {
        Self {
            name,
            category,
            is_active,
            update,
            on_key,
            uses_net: None,
        }
    }

    pub const fn with_net(
        name: &'static str,
        category: AppCategory,
        is_active: fn() -> bool,
        update: fn(),
        on_key: Option<fn(K)>,
        uses_net: fn() -> bool,
    ) -> Self {
        Self {
            name,
            category,
            is_active,
            update,
            on_key,
            uses_net: Some(uses_net),
        }
    }
}

/// Static registry of interactive apps evaluated in priority order.
pub struct AppRegistry<K: 'static = ()> {
    entries: &'static [AppEntry<K>],
}

impl<K: 'static> AppRegistry<K> {
    pub const fn new(entries: &'static [AppEntry<K>]) -> Self {
        Self { entries }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[inline]
    pub const fn entries(&self) -> &'static [AppEntry<K>] {
        self.entries
    }

    /// Returns `true` if any registered app currently owns the NIC for active TCP/TLS I/O.
    #[inline]
    pub fn any_uses_net(&self) -> bool {
        for app in self.entries {
            if let Some(f) = app.uses_net {
                if f() {
                    return true;
                }
            }
        }
        false
    }

    /// Returns the highest-priority currently active app, if any.
    #[inline]
    pub fn active_app(&self) -> Option<&'static AppEntry<K>> {
        for app in self.entries {
            if (app.is_active)() {
                return Some(app);
            }
        }
        None
    }

    /// Returns `true` if any registered app other than `skip_name` is currently active.
    #[inline]
    pub fn any_active_except(&self, skip_name: &str) -> bool {
        for app in self.entries {
            if app.name != skip_name && (app.is_active)() {
                return true;
            }
        }
        false
    }

    /// Tick the active app (if any). Returns `true` if an app was active and updated.
    #[inline]
    pub fn tick_active(&self) -> bool {
        if let Some(app) = self.active_app() {
            (app.update)();
            true
        } else {
            false
        }
    }

    /// Route a decoded key event to the active app if it implements `on_key`.
    /// Returns `true` if an active app handled the key.
    #[inline]
    pub fn dispatch_key(&self, key: K) -> bool {
        for app in self.entries {
            if (app.is_active)() {
                if let Some(handler) = app.on_key {
                    handler(key);
                    return true;
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static APP_A_ACTIVE: AtomicBool = AtomicBool::new(false);
    static APP_B_ACTIVE: AtomicBool = AtomicBool::new(false);
    static APP_B_NET: AtomicBool = AtomicBool::new(false);
    static TICKS: AtomicUsize = AtomicUsize::new(0);
    static LAST_KEY: AtomicUsize = AtomicUsize::new(0);

    fn a_active() -> bool { APP_A_ACTIVE.load(Ordering::Relaxed) }
    fn a_update() { TICKS.fetch_add(1, Ordering::Relaxed); }
    fn a_key(k: u8) { LAST_KEY.store(k as usize, Ordering::Relaxed); }
    fn b_active() -> bool { APP_B_ACTIVE.load(Ordering::Relaxed) }
    fn b_update() { TICKS.fetch_add(10, Ordering::Relaxed); }
    fn b_net() -> bool { APP_B_NET.load(Ordering::Relaxed) }

    static TEST_REG: AppRegistry<u8> = AppRegistry::new(&[
        AppEntry::new("alpha", AppCategory::Game, a_active, a_update, Some(a_key)),
        AppEntry::with_net("beta", AppCategory::Network, b_active, b_update, None, b_net),
    ]);

    #[test]
    fn registry_dispatches_priority_keys_and_net_ownership() {
        APP_A_ACTIVE.store(false, Ordering::Relaxed);
        APP_B_ACTIVE.store(false, Ordering::Relaxed);
        APP_B_NET.store(false, Ordering::Relaxed);
        TICKS.store(0, Ordering::Relaxed);
        LAST_KEY.store(0, Ordering::Relaxed);

        assert_eq!(TEST_REG.len(), 2);
        assert!(!TEST_REG.any_uses_net());
        assert!(!TEST_REG.tick_active());
        assert!(!TEST_REG.dispatch_key(b'x'));

        APP_B_ACTIVE.store(true, Ordering::Relaxed);
        APP_B_NET.store(true, Ordering::Relaxed);
        assert!(TEST_REG.any_uses_net());
        assert!(TEST_REG.any_active_except("alpha"));
        assert!(!TEST_REG.any_active_except("beta"));
        assert!(TEST_REG.tick_active());
        assert_eq!(TICKS.load(Ordering::Relaxed), 10);

        APP_A_ACTIVE.store(true, Ordering::Relaxed);
        assert_eq!(TEST_REG.active_app().unwrap().name, "alpha");
        assert!(TEST_REG.dispatch_key(b'Q'));
        assert_eq!(LAST_KEY.load(Ordering::Relaxed), b'Q' as usize);
        assert!(TEST_REG.tick_active());
        assert_eq!(TICKS.load(Ordering::Relaxed), 11);
    }
}

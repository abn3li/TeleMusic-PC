//! The Addons page in Settings.
use super::rows::model;
use super::{Core, with};
use crate::{
    AddonField, AddonRow, App,
    addons::{self, Addon},
};

impl Core {
    pub fn show_addons(&self) {
        let app = self.app();
        app.set_better_youtube(self.better[0]);
        app.set_better_telegram(self.better[1]);
        app.set_addons(model(self.addons.list.iter().map(|a| self.addon_row(a)).collect()));
    }

    pub fn addon_row(&self, a: &Addon) -> AddonRow {
        let field = |f: &addons::Field| {
            let value = a.value(f).unwrap_or_default();
            let label = |v: &str| f.options.iter().find(|o| o.0 == v).map_or(v, |o| &o.1).to_owned();
            let secret = f.secret();
            AddonField {
                key: f.key.as_str().into(),
                kind: if secret { "password".into() } else { f.kind.as_str().into() },
                label: f.label.as_str().into(),
                help: f.help.as_str().into(),
                hint: if secret && !value.is_empty() {
                    "Saved. Type a new one to change it".into()
                } else {
                    f.placeholder.as_str().into()
                },
                // A key never goes back on screen.
                value: if secret {
                    "".into()
                } else if f.kind == "select" {
                    label(&value).into()
                } else {
                    value.into()
                },
                options: model(f.options.iter().map(|o| o.1.as_str().into()).collect()),
            }
        };
        AddonRow {
            id: a.manifest.id.as_str().into(),
            name: a.manifest.name.as_str().into(),
            version: a.manifest.version.as_str().into(),
            host: a.host().into(),
            about: a.manifest.about.as_str().into(),
            gives: a.manifest.gives().into(),
            note: self.addons.note(&a.manifest.id).into(),
            on: a.on,
            exposed: a.exposed(),
            fields: model(a.manifest.fields.iter().map(field).collect()),
        }
    }

    pub fn addon_find(&mut self, link: String) {
        self.app().set_addon_busy(true);
        self.app().set_addon_text("".into());
        let asker = self.addons.asker();
        self.spawn(async move { asker.read(&link).await }, |c, r| {
            c.app().set_addon_busy(false);
            match r {
                Ok(a) if c.addons.list.iter().any(|x| x.manifest.id == a.manifest.id) => {
                    c.app().set_addon_text(format!("{} is already added.", a.manifest.name).into())
                }
                Ok(a) => {
                    c.app().set_addon_found(c.addon_row(&a));
                    c.addon_found = Some(a);
                    c.app().set_dialog("addon".into());
                }
                Err(e) => c.app().set_addon_text(format!("{e:#}").into()),
            }
        });
    }

    pub fn addon_add(&mut self) {
        if let Some(a) = self.addon_found.take() {
            self.app().set_dialog("".into());
            let (name, id) = (a.manifest.name.clone(), a.manifest.id.clone());
            let ask = !a.manifest.fields.is_empty();
            self.change_addons(|l| l.push(a));
            if ask {
                self.app().set_addon_open(id.into());
            }
            self.toast(format!("Added {name}"));
        }
    }

    pub fn change_addons(&mut self, f: impl FnOnce(&mut Vec<Addon>)) {
        if let Err(e) = self.addons.change(f) {
            self.toast(format!("Couldn't save your addons: {e:#}"));
        }
        self.prefetching.retain(|p| !p.starts_with("addon:"));
        self.show_addons();
    }

    pub fn change_addon(&mut self, id: &str, f: impl FnOnce(&mut Addon)) {
        self.change_addons(|l| _ = l.iter_mut().find(|a| a.manifest.id == id).map(f));
    }

    /// Reads its manifest again: a newer version may do more. Its settings stay.
    pub fn addon_refresh(&mut self, id: String) {
        let Some(link) = self.addons.list.iter().find(|a| a.manifest.id == id).map(|a| a.base.clone()) else { return };
        let asker = self.addons.asker();
        self.spawn(async move { asker.read(&link).await }, move |c, r| match r {
            Ok(new) if new.manifest.id == id => {
                c.toast(format!("{} {} is up to date", new.manifest.name, new.manifest.version));
                c.change_addon(&id, |a| (a.base, a.manifest) = (new.base, new.manifest));
            }
            Ok(_) => c.toast("That link now leads to another addon"),
            Err(e) => c.toast(format!("{e:#}")),
        });
    }

    pub fn addon_set(&mut self, id: &str, key: &str, value: &str) {
        self.change_addon(id, |a| {
            let field = a.manifest.fields.iter().find(|f| f.key == key);
            let value =
                field.and_then(|f| f.options.iter().find(|o| o.1 == value)).map_or(value, |o| &o.0).trim().to_owned();
            // Emptied: back to what the addon starts with.
            if value.is_empty() {
                a.settings.remove(key);
            } else {
                a.settings.insert(key.into(), value);
            }
        });
    }
}

pub fn connect(app: &App) {
    on!(app.on_addon_find, |c, link| c.addon_find(link.into()));
    on!(app.on_addon_add, |c| c.addon_add());
    on!(app.on_addon_on, |c, id, v| c.change_addon(&id, |a| a.on = v));
    on!(app.on_addon_remove, |c, id| c.change_addons(|l| l.retain(|a| a.manifest.id != id.as_str())));
    on!(app.on_addon_refresh, |c, id| c.addon_refresh(id.into()));
    on!(app.on_addon_set, |c, id, key, value| {
        c.addon_set(&id, &key, &value);
        c.toast("Saved")
    });
    on!(app.on_set_better, |c, telegram, v| {
        c.better[telegram as usize] = v;
        c.keep(if telegram { "better_telegram" } else { "better_youtube" }, v);
        c.show_addons()
    });
}

# DECISIONS.md — Entscheidungen

App-ID `de.t2center.App` gewählt — generisch, vermeidet Kollision mit Systemkomponenten.
rust-i18n-Makro im Crate-Root (lib.rs) statt Modul: Makro darf nur einmal pro Crate instanziiert werden.
Sprach-Pipeline: Konfig-Override > LC_ALL/LC_MESSAGES/LANG (Basis-Code vor Länder-Tag, `_`→`-`) > en.
Locale-Dateien initially nur mit Kern-Strings (nav-*) befüllt; Modul-Strings kommen mit den Modulen in allen 16 Sprachen nach — Fallback en verhindert Lücken.
Leerskelett nutzt gtk::HeaderBar im Content-ToolbarView statt AdwHeaderBar+Titelbuttons, bis das echte Header-Design (Theme-/Settings-Buttons) kommt.
Sidebar-Eintrag "Overview" + 7 Module = 8 Zeilen; Dashboard steht oben.
Icon-Namen aus Adwaita-Icon-Thema (symbolic); Screenshot-Kontrollen bestaetigen echte Icons.
AppConfig-Felder: theme/auto-dark/light + accent (#rrggbb, leer=System) + language (leer=OS) — genau die persistierten Regler.
Cargo-Profile: release mit lto+strip für die spätere /usr/local/bin-Installation.
RAM-Einheit: "GB" statt "GiB" (RAM wird als GB verkauft; RAM-GB sind konventionsgemäß binär — kein 1000/1024-Fudge). Größe nicht mehr aus MemTotal (31.2 von 32 wegen Kernel-/Firmware-Reservierungen), sondern sysfs memory*-Blöcke (online) — zeigt die verbaute 32 GB.
# TG Online Tracker (Rust + systemd + MTProto Proxy)

Терминальное TUI-приложение на Rust (`ratatui` + `grammers` + `rusqlite`) для круглосуточного отслеживания онлайн-статусов пользователей Telegram через `systemd --user` сервис.

## Быстрая установка (одной командой)

```bash
curl -fsSL https://raw.githubusercontent.com/KirillxC/tg-online-checker/main/install.sh | bash
```

> После установки положите пару файлов `.session` (Telethon или Pyrogram) и `.json` в `~/.local/share/tg-online-checker/sessions/` и перезапустите сервис:
> ```bash
> systemctl --user restart tg-tracker.service
> ```

## Возможности

- **Фоновый демон в `systemd --user` (`tg-tracker.service`)**: работает 24/7, собирает статистику в SQLite (`tracker.db`) даже когда TUI закрыт.
- **Безопасный вход по `.session` + `.json`**: читает `dc_id` и `auth_key` (поддерживаются форматы Telethon и Pyrogram) + параметры устройства из `.json` (`app_id`, `device`, `sdk`, `app_version`, `lang_code`). Автоматически открывает видимость времени захода на аккаунте, чтобы получать точные статусы.
- **Управление MTProto / SOCKS5 Proxy из TUI (мышкой и клавиатурой)**:
  - Встроенный локальный мост для MTProto Proxy (`tg://proxy?server=...&port=...&secret=...`) с Obfuscated2 (`plain`, `dd`, `ee`).
  - Добавление ссылкой, замер пинга, переключение на лету без перезапуска TUI.
- **3 вида графиков**: почасовой за 24 часа (`1`), 15-минутный таймлайн за сегодня (`2`), по дням за 7 дней (`3`).
- **Мышь и клавиатура (EN + RU)**: клики и скролл мышкой по таблицам, вкладкам и кнопкам; горячие клавиши работают на обеих раскладках.

## Горячие клавиши

- `a` / `ф` — добавить пользователя (`@username`)
- `d` / `в` — удалить выбранного пользователя
- `r` / `к` — принудительно обновить статусы
- `p` / `з` — менеджер MTProto / SOCKS5 прокси
- `s` / `ы` — перезапустить `systemd`-сервис
- `1` / `2` / `3` — переключить график
- `Ctrl+Q` / `Ctrl+Й` — выход из TUI (демон остаётся работать в фоне)

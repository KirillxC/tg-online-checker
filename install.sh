#!/usr/bin/env bash
set -euo pipefail

REPO_URL="${TG_TRACKER_REPO:-https://github.com/KirillxC/tg-online-checker.git}"
INSTALL_DIR="${TG_TRACKER_DIR:-$HOME/.local/share/tg-online-checker}"
BIN_DIR="$HOME/.local/bin"
APPS_DIR="$HOME/.local/share/applications"

echo "==> Установка TG Online Tracker"

for cmd in git cargo; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
        echo "Ошибка: не найден '$cmd'. Установите его и повторите попытку."
        if [ "$cmd" = "cargo" ]; then
            echo "Установить Rust можно командой: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
        fi
        exit 1
    fi
done

mkdir -p "$(dirname "$INSTALL_DIR")" "$BIN_DIR" "$APPS_DIR"

if [ -d "$INSTALL_DIR/.git" ]; then
    echo "==> Обновление репозитория в $INSTALL_DIR..."
    git -C "$INSTALL_DIR" pull --ff-only
else
    echo "==> Клонирование репозитория в $INSTALL_DIR..."
    git clone --depth 1 "$REPO_URL" "$INSTALL_DIR"
fi

mkdir -p "$INSTALL_DIR/sessions"

echo "==> Сборка release-версии (может занять ~1-2 минуты)..."
cargo build --release --manifest-path "$INSTALL_DIR/Cargo.toml"

cp "$INSTALL_DIR/target/release/tg-tracker" "$BIN_DIR/tg-tracker-bin"
chmod +x "$BIN_DIR/tg-tracker-bin"

cat > "$BIN_DIR/tg-tracker" <<EOF
#!/usr/bin/env bash
set -euo pipefail
cd "$INSTALL_DIR"
exec "$BIN_DIR/tg-tracker-bin" "\$@"
EOF
chmod +x "$BIN_DIR/tg-tracker"

cat > "$APPS_DIR/tg-online-tracker.desktop" <<EOF
[Desktop Entry]
Version=1.0
Type=Application
Name=TG Online Tracker
Comment=Отслеживание онлайн-статусов пользователей Telegram с графиками
Exec=$BIN_DIR/tg-tracker
Icon=utilities-system-monitor
Terminal=true
Categories=Network;
Keywords=telegram;tracker;online;tui;
StartupNotify=false
EOF

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
fi

if command -v systemctl >/dev/null 2>&1 && systemctl --user status >/dev/null 2>&1; then
    echo "==> Установка и запуск systemd --user сервиса..."
    "$BIN_DIR/tg-tracker" --install-systemd
else
    echo "==> systemd --user недоступен, пропускаем автозапуск сервиса."
fi

echo ""
echo "Готово! Установка завершена."
echo "1. Положите файлы .session и .json в: $INSTALL_DIR/sessions/"
echo "2. Перезапустите сервис: systemctl --user restart tg-tracker.service"
echo "3. Запустите интерфейс: tg-tracker (или через меню приложений 'TG Online Tracker')"

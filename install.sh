#!/usr/bin/env bash
set -euo pipefail

REPO="KirillxC/tg-online-checker"
INSTALL_DIR="${TG_TRACKER_DIR:-$HOME/.local/share/tg-online-checker}"
BIN_DIR="$HOME/.local/bin"
APPS_DIR="$HOME/.local/share/applications"

echo "==> Установка TG Online Tracker"

for cmd in curl tar; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
        echo "Ошибка: не найден '$cmd'. Установите его и повторите попытку."
        exit 1
    fi
done

ARCH="$(uname -m)"
if [ "$ARCH" != "x86_64" ] && [ "$ARCH" != "amd64" ]; then
    echo "Ошибка: предсобранный бинарник доступен только для x86_64 (обнаружено: $ARCH)."
    exit 1
fi

mkdir -p "$INSTALL_DIR/sessions" "$BIN_DIR" "$APPS_DIR"

ASSET_URL="https://github.com/$REPO/releases/latest/download/tg-tracker-linux-x86_64.tar.gz"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "==> Скачивание последнего релиза с GitHub..."
if ! curl -fsSL "$ASSET_URL" -o "$TMP_DIR/tg-tracker.tar.gz"; then
    echo "Ошибка: не удалось скачать релиз ($ASSET_URL)."
    echo "Убедитесь, что в репозитории создан хотя бы один релиз с тегом v*."
    exit 1
fi

tar -xzf "$TMP_DIR/tg-tracker.tar.gz" -C "$TMP_DIR"
mv "$TMP_DIR/tg-tracker" "$BIN_DIR/tg-tracker-bin"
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

case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *)
        echo ""
        echo "Примечание: добавь ~/.local/bin в PATH, чтобы запускать командой 'tg-tracker':"
        echo "  echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.bashrc && source ~/.bashrc"
        ;;
esac

echo ""
echo "Готово! Установка завершена."
echo "1. Положите файлы .session и .json в: $INSTALL_DIR/sessions/"
echo "2. Перезапустите сервис: systemctl --user restart tg-tracker.service"
echo "3. Запустите интерфейс: tg-tracker"

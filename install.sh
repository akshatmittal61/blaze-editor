#!/bin/bash
set -e

add_to_path() {
    local install_dir="$1"
    
    # Common shell config files
    local shell_rcs=("$HOME/.bashrc" "$HOME/.zshrc" "$HOME/.bash_profile" "$HOME/.profile")
    
    echo "📝 Checking shell configuration files..."
    
    # Update POSIX-compliant shells
    for rc in "${shell_rcs[@]}"; do
        if [ -f "$rc" ]; then
            if ! grep -qF "$install_dir" "$rc"; then
                echo "  - Adding to $rc"
                echo "" >> "$rc"
                echo "# Blaze Editor" >> "$rc"
                echo "export PATH=\"$install_dir:\$PATH\"" >> "$rc"
            else
                echo "  - Already in $rc"
            fi
        fi
    done

    # Update Fish shell
    local fish_config="$HOME/.config/fish/config.fish"
    if [ -f "$fish_config" ]; then
        if ! grep -qF "$install_dir" "$fish_config"; then
            echo "  - Adding to $fish_config"
            echo "" >> "$fish_config"
            echo "# Blaze Editor" >> "$fish_config"
            echo "set -gx PATH \"$install_dir\" \$PATH" >> "$fish_config"
        else
            echo "  - Already in $fish_config"
        fi
    fi
    
    echo "⚠️  Please restart your terminal to apply changes."
}

echo "🔥 Installing Blaze Editor..."

# Build the release binary
echo "📦 Building release binary..."
cargo build --release

# Determine OS and set paths
if [[ "$OSTYPE" == "darwin"* ]]; then
    # macOS
    INSTALL_DIR="$HOME/.local/bin"
    APP_DIR="$HOME/Applications"
    
    echo "🍎 Detected macOS"
    
    # Create directories
    mkdir -p "$INSTALL_DIR"
    mkdir -p "$APP_DIR/Blaze.app/Contents/MacOS"
    mkdir -p "$APP_DIR/Blaze.app/Contents/Resources"
    
    # Copy binary
    cp target/release/blaze-editor "$INSTALL_DIR/blaze"
    cp target/release/blaze-editor "$APP_DIR/Blaze.app/Contents/MacOS/blaze-editor"
    chmod +x "$INSTALL_DIR/blaze"
    chmod +x "$APP_DIR/Blaze.app/Contents/MacOS/blaze-editor"
    
    # Create Info.plist
    cat > "$APP_DIR/Blaze.app/Contents/Info.plist" << 'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>blaze-editor</string>
    <key>CFBundleIdentifier</key>
    <string>com.blaze.editor</string>
    <key>CFBundleName</key>
    <string>Blaze Editor</string>
    <key>CFBundleDisplayName</key>
    <string>Blaze Editor</string>
    <key>CFBundleVersion</key>
    <string>1.0.0</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0.0</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>LSMinimumSystemVersion</key>
    <string>10.13</string>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF
    
    # Create icon (optional - you can replace with actual icon later)
    # For now, we'll skip the icon
    
    # Add to PATH if not already there
    add_to_path "$INSTALL_DIR"
    
    echo "✅ Installed successfully!"
    echo "📁 App installed to: $APP_DIR/Blaze.app"
    echo "🔗 CLI installed to: $INSTALL_DIR/blaze"
    echo ""
    echo "You can now:"
    echo "  1. Find 'Blaze Editor' in your Applications and drag to Dock"
    echo "  2. Use 'blaze' command in terminal (after restart)"
    
else
    # Linux
    INSTALL_DIR="$HOME/.local/bin"
    DESKTOP_DIR="$HOME/.local/share/applications"
    ICON_DIR="$HOME/.local/share/icons"
    
    echo "🐧 Detected Linux"
    
    # Create directories
    mkdir -p "$INSTALL_DIR"
    mkdir -p "$DESKTOP_DIR"
    mkdir -p "$ICON_DIR"
    
    # Copy binary
    cp target/release/blaze-editor "$INSTALL_DIR/blaze"
    chmod +x "$INSTALL_DIR/blaze"
    
    # Create desktop entry
    cat > "$DESKTOP_DIR/blaze-editor.desktop" << EOF
[Desktop Entry]
Version=1.0
Type=Application
Name=Blaze Editor
Comment=Blazing fast text editor
Exec=$INSTALL_DIR/blaze %F
Terminal=false
Categories=Development;TextEditor;
Keywords=text;editor;code;
StartupNotify=true
EOF
    
    chmod +x "$DESKTOP_DIR/blaze-editor.desktop"
    
    # Update desktop database
    if command -v update-desktop-database &> /dev/null; then
        update-desktop-database "$DESKTOP_DIR"
    fi
    
    # Add to PATH if not already there
    add_to_path "$INSTALL_DIR"
    
    echo "✅ Installed successfully!"
    echo "🔗 CLI installed to: $INSTALL_DIR/blaze"
    echo "📁 Desktop entry created"
    echo ""
    echo "You can now:"
    echo "  1. Search for 'Blaze Editor' in your app launcher"
    echo "  2. Use 'blaze' command in terminal (after restart)"
    echo "  3. Right-click files and 'Open With' Blaze Editor"
fi

echo ""
echo "Usage examples:"
echo "  blaze .                    # Open current directory"
echo "  blaze ~/projects/myapp     # Open a project"
echo "  blaze ~/notes.md           # Open a file"
echo ""
echo "🔥 Happy coding!"
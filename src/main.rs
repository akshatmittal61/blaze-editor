use eframe::egui;
use egui::{Color32, FontId, Key, Modifiers, Pos2, Rect, Vec2};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Style, ThemeSet};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;
use walkdir::WalkDir;
use clap::Parser;
use std::env;
use ropey::Rope;
use notify::{Watcher, RecursiveMode};
use notify_debouncer_mini::{new_debouncer, DebouncedEvent};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use git2::{Repository, Status, StatusOptions};
use pulldown_cmark::{Parser as MdParser, html};

#[derive(Parser)]
#[command(name = "blaze")]
#[command(about = "Blazing fast text editor", long_about = None)]
struct Cli {
    path: Option<PathBuf>,
}

fn main() -> Result<(), eframe::Error> {
    let cli = Cli::parse();
    
    let mut initial_path = None;
    let mut is_directory = false;
    
    if let Some(path) = cli.path {
        let resolved_path = if path.is_absolute() {
            path
        } else {
            env::current_dir().unwrap().join(path)
        };
        
        if resolved_path.exists() {
            is_directory = resolved_path.is_dir();
            initial_path = Some(resolved_path);
        }
    }
    
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 600.0]),
        ..Default::default()
    };
    
    eframe::run_native(
        "Blaze Editor",
        options,
        Box::new(move |cc| {
            let mut editor = BlazeEditor::new(cc);
            
            if let Some(path) = initial_path {
                if is_directory {
                    editor.load_directory(path);
                } else {
                    editor.open_file(path);
                }
            }
            
            Box::new(editor)
        }),
    )
}

#[derive(Clone, PartialEq)]
struct Cursor {
    line: usize,
    col: usize,
}

#[derive(Clone)]
struct Selection {
    start: Cursor,
    end: Cursor,
}

#[derive(Clone)]
struct TextBuffer {
    rope: Rope,
    undo_stack: Vec<Rope>,
    redo_stack: Vec<Rope>,
    cursors: Vec<Cursor>,
    selections: Vec<Selection>,
}

impl TextBuffer {
    fn new(content: String) -> Self {
        Self {
            rope: Rope::from_str(&content),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            cursors: vec![Cursor { line: 0, col: 0 }],
            selections: Vec::new(),
        }
    }
    
    fn to_string(&self) -> String {
        self.rope.to_string()
    }
    
    fn save_state(&mut self) {
        self.undo_stack.push(self.rope.clone());
        self.redo_stack.clear();
        if self.undo_stack.len() > 100 {
            self.undo_stack.remove(0);
        }
    }
    
    fn undo(&mut self) -> bool {
        if let Some(state) = self.undo_stack.pop() {
            self.redo_stack.push(self.rope.clone());
            self.rope = state;
            true
        } else {
            false
        }
    }
    
    fn redo(&mut self) -> bool {
        if let Some(state) = self.redo_stack.pop() {
            self.undo_stack.push(self.rope.clone());
            self.rope = state;
            true
        } else {
            false
        }
    }
    
    fn insert_char(&mut self, c: char, cursor: &Cursor) {
        self.save_state();
        let char_idx = self.rope.line_to_char(cursor.line) + cursor.col;
        self.rope.insert_char(char_idx, c);
    }
    
    fn delete_char(&mut self, cursor: &Cursor) {
        self.save_state();
        let char_idx = self.rope.line_to_char(cursor.line) + cursor.col;
        if char_idx > 0 {
            self.rope.remove(char_idx - 1..char_idx);
        }
    }
    
    fn line_count(&self) -> usize {
        self.rope.len_lines()
    }
    
    fn line(&self, idx: usize) -> String {
        if idx < self.line_count() {
            self.rope.line(idx).to_string()
        } else {
            String::new()
        }
    }
}

#[derive(Clone)]
struct EditorTab {
    path: PathBuf,
    buffer: TextBuffer,
    modified: bool,
    last_edit_time: Option<Instant>,
    last_saved_content: String,
    scroll_offset: f32,
    cursor_history: VecDeque<Cursor>,
    history_index: usize,
    folded_lines: Vec<usize>,
}

impl EditorTab {
    fn new(path: PathBuf, content: String) -> Self {
        Self {
            path,
            last_saved_content: content.clone(),
            buffer: TextBuffer::new(content),
            modified: false,
            last_edit_time: None,
            scroll_offset: 0.0,
            cursor_history: VecDeque::from(vec![Cursor { line: 0, col: 0 }]),
            history_index: 0,
            folded_lines: Vec::new(),
        }
    }
    
    fn add_cursor_to_history(&mut self, cursor: Cursor) {
        if self.cursor_history.back() != Some(&cursor) {
            self.cursor_history.truncate(self.history_index + 1);
            self.cursor_history.push_back(cursor);
            if self.cursor_history.len() > 50 {
                self.cursor_history.pop_front();
            } else {
                self.history_index += 1;
            }
        }
    }
    
    fn navigate_back(&mut self) {
        if self.history_index > 0 {
            self.history_index -= 1;
            if let Some(cursor) = self.cursor_history.get(self.history_index) {
                self.buffer.cursors = vec![cursor.clone()];
            }
        }
    }
    
    fn navigate_forward(&mut self) {
        if self.history_index < self.cursor_history.len() - 1 {
            self.history_index += 1;
            if let Some(cursor) = self.cursor_history.get(self.history_index) {
                self.buffer.cursors = vec![cursor.clone()];
            }
        }
    }
}

#[derive(Clone)]
struct FileTreeNode {
    path: PathBuf,
    is_dir: bool,
    expanded: bool,
    children: Vec<FileTreeNode>,
    git_status: Option<Status>,
}

enum FileWatchEvent {
    Modified(PathBuf),
    Created(PathBuf),
    Deleted(PathBuf),
}

struct GitStatus {
    repo: Option<Repository>,
    current_branch: String,
    file_statuses: HashMap<PathBuf, Status>,
}

impl GitStatus {
    fn new(root: &Path) -> Self {
        let repo = Repository::discover(root).ok();
        let current_branch = repo.as_ref()
            .and_then(|r| r.head().ok())
            .and_then(|h| h.shorthand().map(|s| s.to_string()))
            .unwrap_or_else(|| "No branch".to_string());
        
        let mut file_statuses = HashMap::new();
        
        if let Some(repo) = &repo {
            if let Ok(statuses) = repo.statuses(Some(StatusOptions::new().include_untracked(true))) {
                for entry in statuses.iter() {
                    if let Some(path) = entry.path() {
                        let full_path = root.join(path);
                        file_statuses.insert(full_path, entry.status());
                    }
                }
            }
        }
        
        Self {
            repo,
            current_branch,
            file_statuses,
        }
    }
    
    fn get_status(&self, path: &Path) -> Option<Status> {
        self.file_statuses.get(path).copied()
    }
}

enum PanelMode {
    Editor,
    MarkdownPreview,
}

struct SplitPane {
    tabs: Vec<usize>,
    active_tab: usize,
    mode: PanelMode,
}

struct BlazeEditor {
    tabs: Vec<EditorTab>,
    active_tab: usize,
    dark_mode: bool,
    syntax_set: SyntaxSet,
    theme_set: ThemeSet,
    root_dir: Option<PathBuf>,
    file_tree: Vec<FileTreeNode>,
    search_query: String,
    replace_query: String,
    search_results: Vec<(PathBuf, Vec<(usize, String)>)>,
    show_search_panel: bool,
    show_replace: bool,
    zoom_level: f32,
    auto_save_enabled: bool,
    auto_save_delay: Duration,
    file_watcher_rx: Option<Receiver<Result<Vec<DebouncedEvent>, notify::Error>>>,
    recent_files: VecDeque<PathBuf>,
    command_palette_open: bool,
    command_palette_query: String,
    command_palette_selected: usize,
    all_files_cache: Vec<PathBuf>,
    git_status: Option<GitStatus>,
    vim_mode: bool,
    vim_command: String,
    split_panes: Vec<SplitPane>,
    active_pane: usize,
    config: EditorConfig,
}

#[derive(Clone)]
struct EditorConfig {
    font_size: f32,
    tab_size: usize,
    theme: String,
    show_line_numbers: bool,
    show_minimap: bool,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            font_size: 14.0,
            tab_size: 4,
            theme: "dark".to_string(),
            show_line_numbers: true,
            show_minimap: true,
        }
    }
}

impl BlazeEditor {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        let theme_set = ThemeSet::load_defaults();
        
        Self {
            tabs: Vec::new(),
            active_tab: 0,
            dark_mode: true,
            syntax_set,
            theme_set,
            root_dir: None,
            file_tree: Vec::new(),
            search_query: String::new(),
            replace_query: String::new(),
            search_results: Vec::new(),
            show_search_panel: false,
            show_replace: false,
            zoom_level: 1.0,
            auto_save_enabled: true,
            auto_save_delay: Duration::from_secs(1),
            file_watcher_rx: None,
            recent_files: VecDeque::new(),
            command_palette_open: false,
            command_palette_query: String::new(),
            command_palette_selected: 0,
            all_files_cache: Vec::new(),
            git_status: None,
            vim_mode: false,
            vim_command: String::new(),
            split_panes: vec![SplitPane {
                tabs: Vec::new(),
                active_tab: 0,
                mode: PanelMode::Editor,
            }],
            active_pane: 0,
            config: EditorConfig::default(),
        }
    }
    
    fn setup_file_watcher(&mut self) {
        if let Some(root) = &self.root_dir {
            let (tx, rx) = channel();
            let root = root.clone();
            
            std::thread::spawn(move || {
                let mut debouncer = new_debouncer(Duration::from_millis(500), tx).unwrap();
                debouncer.watcher().watch(&root, RecursiveMode::Recursive).unwrap();
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
            
            self.file_watcher_rx = Some(rx);
        }
    }
    
    fn check_file_watcher(&mut self) {
        if let Some(rx) = self.file_watcher_rx.take() {
            while let Ok(Ok(events)) = rx.try_recv() {
                for event in events {
                    for path in event.path.iter() {
                        for tab in &mut self.tabs {
                            if tab.path == *path && !tab.modified {
                                if let Ok(content) = fs::read_to_string(&tab.path) {
                                    tab.buffer = TextBuffer::new(content.clone());
                                    tab.last_saved_content = content;
                                }
                            }
                        }
                    }
                }
                self.refresh_git_status();
            }
            self.file_watcher_rx = Some(rx);
        }
    }
    
    fn open_file(&mut self, path: PathBuf) {
        for (i, tab) in self.tabs.iter().enumerate() {
            if tab.path == path {
                self.active_tab = i;
                return;
            }
        }
        
        if let Ok(content) = fs::read_to_string(&path) {
            let tab = EditorTab::new(path.clone(), content);
            self.tabs.push(tab);
            self.active_tab = self.tabs.len() - 1;
            self.add_to_recent_files(path);
        }
    }
    
    fn add_to_recent_files(&mut self, path: PathBuf) {
        self.recent_files.retain(|p| p != &path);
        self.recent_files.push_front(path);
        if self.recent_files.len() > 20 {
            self.recent_files.pop_back();
        }
    }
    
    fn save_current_tab(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            let content = tab.buffer.to_string();
            if let Ok(_) = fs::write(&tab.path, &content) {
                tab.modified = false;
                tab.last_saved_content = content;
                tab.last_edit_time = None;
            }
        }
    }
    
    fn auto_save_check(&mut self) {
        if !self.auto_save_enabled {
            return;
        }
        
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            if let Some(last_edit) = tab.last_edit_time {
                if last_edit.elapsed() >= self.auto_save_delay && tab.modified {
                    let content = tab.buffer.to_string();
                    if let Ok(_) = fs::write(&tab.path, &content) {
                        tab.modified = false;
                        tab.last_saved_content = content;
                        tab.last_edit_time = None;
                    }
                }
            }
        }
    }
    
    fn close_tab(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.tabs.remove(index);
            if self.active_tab >= self.tabs.len() && self.active_tab > 0 {
                self.active_tab -= 1;
            }
        }
    }
    
    fn load_directory(&mut self, path: PathBuf) {
        self.root_dir = Some(path.clone());
        self.file_tree = self.build_file_tree(&path);
        self.cache_all_files();
        self.setup_file_watcher();
        self.refresh_git_status();
    }
    
    fn refresh_git_status(&mut self) {
        if let Some(root) = &self.root_dir {
            self.git_status = Some(GitStatus::new(root));
        }
    }
    
    fn cache_all_files(&mut self) {
        self.all_files_cache.clear();
        if let Some(root) = &self.root_dir {
            for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
                if entry.file_type().is_file() {
                    let path = entry.path().to_path_buf();
                    let name = path.file_name().unwrap().to_string_lossy();
                    if !name.starts_with('.') {
                        self.all_files_cache.push(path);
                    }
                }
            }
        }
    }
    
    fn build_file_tree(&self, path: &Path) -> Vec<FileTreeNode> {
        let mut nodes = Vec::new();
        
        if let Ok(entries) = fs::read_dir(path) {
            let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).collect();
            entries.sort_by_key(|e| e.path());
            
            for entry in entries {
                let path = entry.path();
                let file_name = path.file_name().unwrap().to_string_lossy();
                
                if file_name.starts_with('.') || 
                   file_name == "node_modules" || 
                   file_name == "target" {
                    continue;
                }
                
                let is_dir = path.is_dir();
                let children = if is_dir {
                    self.build_file_tree(&path)
                } else {
                    Vec::new()
                };
                
                let git_status = self.git_status.as_ref()
                    .and_then(|gs| gs.get_status(&path));
                
                nodes.push(FileTreeNode {
                    path,
                    is_dir,
                    expanded: false,
                    children,
                    git_status,
                });
            }
        }
        
        nodes
    }
    
    fn search_in_files(&mut self, query: &str) {
        self.search_results.clear();
        
        if let Some(root) = &self.root_dir {
            for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
                if entry.file_type().is_file() {
                    if let Ok(content) = fs::read_to_string(entry.path()) {
                        let mut matches = Vec::new();
                        for (line_num, line) in content.lines().enumerate() {
                            if line.contains(query) {
                                matches.push((line_num + 1, line.to_string()));
                            }
                        }
                        if !matches.is_empty() {
                            self.search_results.push((entry.path().to_path_buf(), matches));
                        }
                    }
                }
            }
        }
    }
    
    fn replace_in_files(&mut self, search: &str, replace: &str) {
        for (path, _) in &self.search_results.clone() {
            if let Ok(content) = fs::read_to_string(path) {
                let new_content = content.replace(search, replace);
                let _ = fs::write(path, new_content);
            }
        }
        self.search_in_files(search);
    }
    
    fn format_json(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            let content = tab.buffer.to_string();
            if let Ok(json_value) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Ok(formatted) = serde_json::to_string_pretty(&json_value) {
                    tab.buffer = TextBuffer::new(formatted);
                    tab.modified = true;
                    tab.last_edit_time = Some(Instant::now());
                }
            }
        }
    }
    
    fn render_command_palette(&mut self, ctx: &egui::Context) {
        if !self.command_palette_open {
            return;
        }
        
        egui::Window::new("Command Palette")
            .fixed_pos(Pos2::new(
                ctx.screen_rect().width() / 2.0 - 300.0,
                ctx.screen_rect().height() / 4.0,
            ))
            .fixed_size(Vec2::new(600.0, 400.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let response = ui.text_edit_singleline(&mut self.command_palette_query);
                    if response.changed() {
                        self.command_palette_selected = 0;
                    }
                    response.request_focus();
                });
                
                ui.separator();
                
                egui::ScrollArea::vertical().show(ui, |ui| {
                    let matcher = SkimMatcherV2::default();
                    let mut matches: Vec<(i64, PathBuf)> = self.all_files_cache
                        .iter()
                        .filter_map(|path| {
                            let name = path.file_name()?.to_string_lossy();
                            let score = matcher.fuzzy_match(&name, &self.command_palette_query)?;
                            Some((score, path.clone()))
                        })
                        .collect();
                    
                    matches.sort_by(|a, b| b.0.cmp(&a.0));
                    matches.truncate(20);
                    
                    for (idx, (_, path)) in matches.iter().enumerate() {
                        let selected = idx == self.command_palette_selected;
                        let name = path.file_name().unwrap().to_string_lossy();
                        let relative = if let Some(root) = &self.root_dir {
                            path.strip_prefix(root).unwrap_or(path)
                        } else {
                            path.as_path()
                        };
                        
                        if ui.selectable_label(selected, format!("{}\n  {}", name, relative.display())).clicked() {
                            self.open_file((*path).clone());
                            self.command_palette_open = false;
                            self.command_palette_query.clear();
                        }
                    }
                });
            });
    }
    
    fn create_new_file(&mut self) {
        let root = if let Some(root) = &self.root_dir {
            root.clone()
        } else {
            return;
        };

        if let Some(filename) = rfd::FileDialog::new()
            .set_directory(&root)
            .save_file() 
        {
            let _ = fs::write(&filename, "");
            self.open_file(filename);
            self.file_tree = self.build_file_tree(&root);
            self.cache_all_files();
        }
    }
}

impl eframe::App for BlazeEditor {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.auto_save_check();
        self.check_file_watcher();
        
        ctx.request_repaint_after(Duration::from_millis(100));
        
        ctx.input(|i| {
            let cmd = if cfg!(target_os = "macos") {
                i.modifiers.command
            } else {
                i.modifiers.ctrl
            };
            
            if cmd && i.key_pressed(Key::S) {
                self.save_current_tab();
            }
            
            if cmd && i.key_pressed(Key::W) {
                self.close_tab(self.active_tab);
            }
            
            if cmd && i.key_pressed(Key::F) {
                self.show_search_panel = !self.show_search_panel;
            }
            
            if cmd && i.key_pressed(Key::P) {
                self.command_palette_open = !self.command_palette_open;
                self.command_palette_query.clear();
            }
            
            if cmd && i.key_pressed(Key::N) {
                self.create_new_file();
            }
            
            if cmd && i.modifiers.shift && i.key_pressed(Key::F) {
                self.format_json();
            }
            
            if cmd && i.key_pressed(Key::Z) && !i.modifiers.shift {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    if tab.buffer.undo() {
                        tab.modified = true;
                    }
                }
            }
            
            if cmd && (i.key_pressed(Key::Y) || (i.modifiers.shift && i.key_pressed(Key::Z))) {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    if tab.buffer.redo() {
                        tab.modified = true;
                    }
                }
            }
            
            /* Zoom in temporarily disabled due to egui version compatibility
            if cmd && (i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)) {
                self.zoom_level = (self.zoom_level + 0.1).min(3.0);
            }
            */
            if cmd && i.key_pressed(Key::Minus) {
                self.zoom_level = (self.zoom_level - 0.1).max(0.5);
            }
            if cmd && i.key_pressed(Key::Num0) {
                self.zoom_level = 1.0;
            }
            
            if i.modifiers.alt && i.key_pressed(Key::ArrowLeft) {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.navigate_back();
                }
            }
            if i.modifiers.alt && i.key_pressed(Key::ArrowRight) {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.navigate_forward();
                }
            }
            
            if self.command_palette_open {
                if i.key_pressed(Key::ArrowDown) {
                    self.command_palette_selected += 1;
                }
                if i.key_pressed(Key::ArrowUp) && self.command_palette_selected > 0 {
                    self.command_palette_selected -= 1;
                }
                if i.key_pressed(Key::Enter) {
                    // Open selected file
                }
                if i.key_pressed(Key::Escape) {
                    self.command_palette_open = false;
                }
            }
        });
        
        let mut style = (*ctx.style()).clone();
        for (_text_style, font_id) in style.text_styles.iter_mut() {
            font_id.size = self.config.font_size * self.zoom_level;
        }
        ctx.set_style(style);
        
        egui::TopBottomPanel::top("menu_bar").show(ctx, |ui| {
            egui::menu::bar(ui, |ui| {
                ui.menu_button("File", |ui| {
                    if ui.button("📁 Open Folder...").clicked() {
                        if let Some(path) = rfd::FileDialog::new().pick_folder() {
                            self.load_directory(path);
                        }
                        ui.close_menu();
                    }
                    if ui.button("📄 Open File...").clicked() {
                        if let Some(path) = rfd::FileDialog::new().pick_file() {
                            self.open_file(path);
                        }
                        ui.close_menu();
                    }
                    if ui.button("✨ New File").clicked() {
                        self.create_new_file();
                        ui.close_menu();
                    }
                    ui.separator();
                    ui.menu_button("📋 Recent Files", |ui| {
                        for path in self.recent_files.clone() {
                            if ui.button(path.display().to_string()).clicked() {
                                self.open_file(path);
                                ui.close_menu();
                            }
                        }
                    });
                    ui.separator();
                    if ui.button("💾 Save").clicked() {
                        self.save_current_tab();
                        ui.close_menu();
                    }
                });
                
                ui.menu_button("Edit", |ui| {
                    if ui.button("↶ Undo (Cmd+Z)").clicked() {
                        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                            tab.buffer.undo();
                        }
                        ui.close_menu();
                    }
                    if ui.button("↷ Redo (Cmd+Y)").clicked() {
                        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                            tab.buffer.redo();
                        }
                        ui.close_menu();
                    }
                });
                
                ui.menu_button("View", |ui| {
                    if ui.button(if self.dark_mode { "☀ Light Mode" } else { "🌙 Dark Mode" }).clicked() {
                        self.dark_mode = !self.dark_mode;
                        ctx.set_visuals(if self.dark_mode {
                            egui::Visuals::dark()
                        } else {
                            egui::Visuals::light()
                        });
                        ui.close_menu();
                    }
                    
                    ui.separator();
                    
                    if ui.checkbox(&mut self.auto_save_enabled, "💾 Auto-save").clicked() {
                        ui.close_menu();
                    }
                    
                    if ui.checkbox(&mut self.vim_mode, "⌨️  Vim Mode").clicked() {
                        ui.close_menu();
                    }
                    
                    if ui.checkbox(&mut self.config.show_line_numbers, "🔢 Line Numbers").clicked() {
                        ui.close_menu();
                    }
                    
                    if ui.checkbox(&mut self.config.show_minimap, "🗺️ Minimap").clicked() {
                        ui.close_menu();
                    }
                });
                
                ui.menu_button("Search", |ui| {
                    if ui.button("🔍 Search in Files (Cmd+F)").clicked() {
                        self.show_search_panel = true;
                        ui.close_menu();
                    }
                    if ui.button("🎯 Command Palette (Cmd+P)").clicked() {
                        self.command_palette_open = true;
                        ui.close_menu();
                    }
                });
            });
        });
        
        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if let Some(tab) = self.tabs.get(self.active_tab) {
                    ui.label(format!("📄 {}", tab.path.display()));
                    ui.separator();
                    if tab.modified {
                        ui.label("● Modified");
                    }
                    ui.separator();
                    ui.label(format!("Line {}, Col {}", 
                        tab.buffer.cursors.first().map(|c| c.line + 1).unwrap_or(0),
                        tab.buffer.cursors.first().map(|c| c.col + 1).unwrap_or(0)
                    ));
                    ui.separator();
                    ui.label(format!("Zoom: {:.0}%", self.zoom_level * 100.0));
                    ui.separator();
                    ui.label(if self.auto_save_enabled { "✓ Auto-save" } else { "✗ Auto-save" });
                    if self.vim_mode {
                        ui.separator();
                        ui.label("⌨️ VIM");
                    }
                    if let Some(git) = &self.git_status {
                        ui.separator();
                        ui.label(format!("🌿 {}", git.current_branch));
                    }
                }
            });
        });
        
        if self.root_dir.is_some() {
            egui::SidePanel::left("file_tree").min_width(200.0).show(ctx, |ui| {
                ui.heading("Files");
                ui.separator();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    self.render_file_tree(ui, &self.file_tree.clone());
                });
            });
        }
        
        if self.show_search_panel {
            egui::SidePanel::right("search_panel").min_width(300.0).show(ctx, |ui| {
                ui.heading("Search & Replace");
                ui.horizontal(|ui| {
                    ui.label("Find:");
                    ui.text_edit_singleline(&mut self.search_query);
                });
                
                if self.show_replace {
                    ui.horizontal(|ui| {
                        ui.label("Replace:");
                        ui.text_edit_singleline(&mut self.replace_query);
                    });
                }
                
                ui.horizontal(|ui| {
                    if ui.button("🔍 Search").clicked() {
                        let query = self.search_query.clone();
                        self.search_in_files(&query);
                    }
                    if ui.button("🔄 Replace All").clicked() {
                        let search = self.search_query.clone();
                        let replace = self.replace_query.clone();
                        self.replace_in_files(&search, &replace);
                    }
                    if ui.button(if self.show_replace { "Hide Replace" } else { "Show Replace" }).clicked() {
                        self.show_replace = !self.show_replace;
                    }
                });
                
                ui.separator();
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (path, matches) in &self.search_results.clone() {
                        ui.collapsing(path.file_name().unwrap().to_string_lossy(), |ui| {
                            for (line_num, line) in matches {
                                if ui.button(format!("{}:  {}", line_num, line)).clicked() {
                                    self.open_file(path.clone());
                                }
                            }
                        });
                    }
                });
            });
        }
        
        if !self.tabs.is_empty() {
            egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let tabs = self.tabs.clone();
                    for (i, tab) in tabs.iter().enumerate() {
                        let mut label = tab.path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string();
                        if tab.modified {
                            label.push_str(" ●");
                        }
                        
                        if ui.selectable_label(i == self.active_tab, label).clicked() {
                            self.active_tab = i;
                        }
                        
                        if ui.small_button("×").clicked() {
                            self.close_tab(i);
                        }
                    }
                });
            });
        }
        
        self.render_command_palette(ctx);
        
        egui::CentralPanel::default().show(ctx, |ui| {
            if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                Self::render_editor(ui, tab, &self.syntax_set, &self.theme_set, &self.config, self.dark_mode, self.zoom_level);
            } else {
                ui.centered_and_justified(|ui| {
                    ui.vertical_centered(|ui| {
                        ui.heading("🔥 Blaze Editor");
                        ui.add_space(20.0);
                        ui.label("Press Cmd+P to open a file");
                        ui.label("Press Cmd+N to create a new file");
                        ui.label("Drag and drop files to open");
                    });
                });
            }
        });
    }
}

impl BlazeEditor {
    fn render_file_tree(&mut self, ui: &mut egui::Ui, nodes: &[FileTreeNode]) {
        for node in nodes {
            let icon = if node.is_dir { "📁" } else { "📄" };
            let name = node.path.file_name().unwrap().to_string_lossy();
            
            let git_indicator = if let Some(status) = node.git_status {
                if status.is_wt_new() { " +" }
                else if status.is_wt_modified() { " ●" }
                else if status.is_wt_deleted() { " ✗" }
                else { "" }
            } else {
                ""
            };
            
            if node.is_dir {
                let id = ui.make_persistent_id(&node.path);
                egui::collapsing_header::CollapsingState::load_with_default_open(
                    ui.ctx(),
                    id,
                    false,
                )
                .show_header(ui, |ui| {
                    ui.label(format!("{} {}{}", icon, name, git_indicator));
                })
                .body(|ui| {
                    self.render_file_tree(ui, &node.children);
                });
            } else {
                if ui.button(format!("{} {}{}", icon, name, git_indicator)).clicked() {
                    self.open_file(node.path.clone());
                }
            }
        }
    }
    
    fn render_editor(
        ui: &mut egui::Ui,
        tab: &mut EditorTab,
        syntax_set: &SyntaxSet,
        theme_set: &ThemeSet,
        config: &EditorConfig,
        dark_mode: bool,
        zoom_level: f32,
    ) {
        let theme_name = if dark_mode { "base16-ocean.dark" } else { "base16-ocean.light" };
        let theme = theme_set.themes[theme_name].clone();
        
        let extension = tab.path.extension()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        
        // Check if markdown for preview mode
        let is_markdown = extension == "md" || extension == "markdown";
        
        ui.horizontal(|ui| {
            if is_markdown {
                if ui.button("📝 Edit").clicked() {
                    // Switch to edit mode
                }
                if ui.button("👁 Preview").clicked() {
                    // Render markdown preview
                    let content = tab.buffer.to_string();
                    let parser = MdParser::new(&content);
                    let mut html_output = String::new();
                    html::push_html(&mut html_output, parser);
                    // Display HTML in panel (simplified for now)
                }
            }
            
            if extension == "json" {
                if ui.button("🔧 Format JSON").clicked() {
                    let content = tab.buffer.to_string();
                    if let Ok(json_value) = serde_json::from_str::<serde_json::Value>(&content) {
                        if let Ok(formatted) = serde_json::to_string_pretty(&json_value) {
                            tab.buffer = TextBuffer::new(formatted);
                            tab.modified = true;
                            tab.last_edit_time = Some(Instant::now());
                        }
                    }
                }
            }
        });
        
        ui.separator();
        
        let syntax = syntax_set.find_syntax_by_extension(extension)
            .or_else(|| syntax_set.find_syntax_by_extension("txt"))
            .unwrap();
        
        ui.horizontal(|ui| {
            egui::ScrollArea::vertical()
                .id_source("editor_scroll")
                .show(ui, |ui| {
                    let mut highlighter = HighlightLines::new(syntax, &theme);
                    let font_id = FontId::monospace(config.font_size * zoom_level);
                    
                    let line_count = tab.buffer.line_count();
                    for line_num in 0..line_count {
                        if tab.folded_lines.contains(&line_num) {
                            continue;
                        }
                        
                        ui.horizontal(|ui| {
                            if config.show_line_numbers {
                                ui.label(
                                    egui::RichText::new(format!("{:4} ", line_num + 1))
                                        .color(Color32::GRAY)
                                        .font(font_id.clone())
                                );
                            }
                            
                            let line = tab.buffer.line(line_num);
                            let ranges = highlighter.highlight_line(&line, syntax_set).unwrap();
                            
                            for (style, text) in ranges {
                                let color = Color32::from_rgb(
                                    style.foreground.r,
                                    style.foreground.g,
                                    style.foreground.b,
                                );
                                ui.label(egui::RichText::new(text).color(color).font(font_id.clone()));
                            }
                        });
                    }
                });
            
            if config.show_minimap {
                egui::ScrollArea::vertical()
                    .id_source("minimap")
                    .max_width(100.0)
                    .show(ui, |ui| {
                        ui.label("Minimap");
                        // Simplified minimap rendering
                        for line_num in 0..tab.buffer.line_count().min(100) {
                            let line = tab.buffer.line(line_num);
                            if !line.trim().is_empty() {
                                ui.label(egui::RichText::new("─").small());
                            }
                        }
                    });
            }
        });
        
        ui.separator();
        
        let mut content = tab.buffer.to_string();
        let response = ui.add(
            egui::TextEdit::multiline(&mut content)
                .font(FontId::monospace(config.font_size * zoom_level))
                .desired_width(f32::INFINITY)
                .desired_rows(25)
                .code_editor()
        );
        
        if response.changed() {
            tab.buffer = TextBuffer::new(content);
            tab.modified = true;
            tab.last_edit_time = Some(Instant::now());
        }
    }
}
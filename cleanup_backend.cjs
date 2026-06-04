const fs = require('fs');

let autonomous = fs.readFileSync('src-tauri/src/autonomous.rs', 'utf8');

// Remove autonomous_run_probe
autonomous = autonomous.replace(/#\[tauri::command\]\npub fn autonomous_run_probe[\s\S]*?Ok\(summary\)\n\}\n/, '');

// Remove run_tamper_probe
autonomous = autonomous.replace(/fn run_tamper_probe[\s\S]*?Ok\(!validate_lines_against_head\(&lines, Some\(&committed\)\)\.valid\)\n\}\n/, '');

// Remove probe_line
autonomous = autonomous.replace(/fn probe_line[\s\S]*?\}\n/, '');

fs.writeFileSync('src-tauri/src/autonomous.rs', autonomous, 'utf8');

let lib = fs.readFileSync('src-tauri/src/lib.rs', 'utf8');
lib = lib.replace(/\s*autonomous::autonomous_run_probe,/, '');
fs.writeFileSync('src-tauri/src/lib.rs', lib, 'utf8');

console.log("Backend cleanup done");

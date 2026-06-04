const fs = require('fs');

let autonomous = fs.readFileSync('src-tauri/src/autonomous.rs', 'utf8');

// Remove AutonomousProbeSummary
autonomous = autonomous.replace(/#\[derive\(Debug, Clone, Serialize\)\]\n#\[serde\(rename_all = "camelCase"\)\]\npub struct AutonomousProbeSummary \{[\s\S]*?\}\n/, '');

// Remove probe_lock from AutonomousState
autonomous = autonomous.replace(/    probe_lock: Mutex<\(\)>,\n/, '');
autonomous = autonomous.replace(/            probe_lock: Mutex::new\(\(\)\),\n/, '');

// Remove validate_real_chain
autonomous = autonomous.replace(/    fn validate_real_chain\(&self, paths: &CodeDwellerPaths\) -> CommandResult<bool> \{[\s\S]*?Ok\(true\)\n    \}\n/, '');

fs.writeFileSync('src-tauri/src/autonomous.rs', autonomous, 'utf8');

// Now check if AutonomousProbeFailed is unused.
let commands = fs.readFileSync('src-tauri/src/commands.rs', 'utf8');
let unusedProbeFailed = !commands.includes('AutonomousProbeFailed') || commands.match(/AutonomousProbeFailed/g).length === 1; 
if (unusedProbeFailed) {
  // It's defined but not constructed anywhere if it's only 1 match. 
  // But wait, it's matched in other files. Let's just remove the definition and the matches.
}

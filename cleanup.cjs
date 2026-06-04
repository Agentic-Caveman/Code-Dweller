const fs = require('fs');
let app = fs.readFileSync('src/App.tsx', 'utf8');

// 1. Remove VerificationBadge imports
app = app.replace(/import \{ [a-zA-Z]+VerificationBadge \} from "\.\/components\/[a-zA-Z]+VerificationBadge";\n/g, '');
app = app.replace(/import \{ ExecutionStreamProbeBadge \} from "\.\/components\/ExecutionStreamProbeBadge";\n/g, '');
app = app.replace(/import \{ DebugBridgeTargetFixture \} from "\.\/components\/DebugBridgeTargetFixture";\n/g, '');

// 2. Remove showVerification definition and filter
app = app.replace(/const verificationFilter = new Set<string>\(\[.*?\]\);\n+/s, '');
app = app.replace(/function showVerification\(chunk: string\): boolean \{\n  return verificationFilter\.size === 0 \|\| verificationFilter\.has\(chunk\);\n\}\n+/s, '');
// Fallback if verificationFilter is already gone
app = app.replace(/function showVerification\(chunk: string\): boolean \{\s*return verificationFilter\.size === 0 \|\| verificationFilter\.has\(chunk\);\s*}\n/m, '');

// 3. Remove showVerification renders
app = app.replace(/^\s*\{showVerification\("[^"]+"\).*\n/gm, '');

// 4. Remove fake dashboard sections from JSX
app = app.replace(/\s*<ActiveTaskHero setActiveView=\{setActiveView\} \/>\n/g, '\n');
app = app.replace(/\s*<TaskQueue \/>\n/g, '\n');
app = app.replace(/\s*<SystemPanel \/>\n/g, '\n');

// 5. Remove the function definitions entirely
// ActiveTaskHero
app = app.replace(/function ActiveTaskHero[\s\S]*?\}\n(?=\nfunction SmallButton)/, '');
// TaskQueue
app = app.replace(/function TaskQueue[\s\S]*?\}\n(?=\nfunction SystemPanel)/, '');
// SystemPanel
app = app.replace(/function SystemPanel[\s\S]*?\}\n(?=\nfunction RecentSessions)/, '');

fs.writeFileSync('src/App.tsx', app, 'utf8');

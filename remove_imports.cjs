const fs = require('fs');
let app = fs.readFileSync('src/App.tsx', 'utf8');
app = app.split('\n').filter(line => !line.includes('VerificationBadge') && !line.includes('ProbeBadge') && !line.includes('DebugBridgeTargetFixture')).join('\n');
fs.writeFileSync('src/App.tsx', app, 'utf8');

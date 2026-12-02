const fs = require('fs');
const path = require('path');
const p = process.argv[2];
let t = fs.readFileSync(p, 'utf8');
if (!t.includes('"dsh-startup-hook"')) {
  // 观察者目录由本脚本位置推导，不再硬编码绝对路径：
  // 工程改名 / 搬家后，硬编码的 link 目标会指向不存在的目录，
  // 而 junction 指向空目录时插件会静默失效（observer.jsonl 不再更新）。
  const observer = path.resolve(__dirname, '..', 'observer').replace(/\\/g, '/');
  t = t.replace(
    /("dsh-skill-mcp-panel": "[^"]+",\n)/,
    `$1    "dsh-startup-hook": "link:${observer}",\n`
  );
  t = t.replace(
    /("@deepseek-ai\/dsh-experimental-auto-review",\n)/,
    '$1        "dsh-startup-hook",\n'
  );
  fs.writeFileSync(p, t, 'utf8');
}
const j = JSON.parse(fs.readFileSync(p, 'utf8'));
console.log('[json] deps含hook=' + !!j.dependencies['dsh-startup-hook'] +
  ' bundles含hook=' + j.dsh.profile.bundles.includes('dsh-startup-hook') +
  ' deps=' + Object.keys(j.dependencies).length +
  ' bundles=' + j.dsh.profile.bundles.length);

import sys
p = sys.argv[1]
s = open(p, encoding="utf-8").read()
old = '''        if self.folding.is_some() {
            self.backend.follow_volumes();
        }
        if id == self.default {
'''
new = '''        if self.folding.is_some() {
            self.backend.follow_volumes();
            // Once it showed, the others had the level asked for last.
            let shown = level(&mut self.backend, self.default) as f32;
            let has = shown > 0.0 && (self.wanted.0 - shown).abs() < ROUNDED;
            if id == self.default && self.streams && !self.silent && has {
                self.kept = self.law(false);
            }
        }
        if id == self.default {
'''
assert s.count(old) == 1
open(p, "w", encoding="utf-8", newline="").write(s.replace(old, new))

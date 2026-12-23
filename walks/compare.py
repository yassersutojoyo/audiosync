# With and without the repair, order by order.
import sys,collections
def read(p):
    out={}
    for l in open(p,encoding='utf-8'):
        a=l.rstrip('\n').split('\t'); out[(a[0],int(a[1]))]=a[2:]
    return out
new,old=read(sys.argv[1]),read(sys.argv[2])
assert new.keys()==old.keys()
bad=0
import re
kind=lambda w: re.sub(r'[\d.-]+','#',w)[:90]
for w in sorted({k[0] for k in new}):
    ks=[k for k in sorted(new) if k[0]==w]
    red_new={k[1] for k in ks if new[k][2]}; red_old={k[1] for k in ks if old[k][2]}
    differ=[k for k in ks if new[k][0]!=old[k][0]]
    print(f'== {w}: {len(ks)} orders; red with the repair {len(red_new)}, without {len(red_old)}; written otherwise in {len(differ)}')
    print('red without:',dict(collections.Counter(kind(old[(w,s)][2]) for s in red_old)))
    print('red with:',dict(collections.Counter(kind(new[(w,s)][2]) for s in red_new)))
    only=sorted(red_new-red_old); gone=sorted(red_old-red_new)
    print(f'ONLY WITH the repair ({len(only)}):',only)
    print(f'GONE with the repair ({len(gone)}):',gone)
    moved=[s for s in sorted(red_new&red_old) if new[(w,s)][1:3]!=old[(w,s)][1:3]]
    print(f'RED IN BOTH, otherwise ({len(moved)}):',moved)
    for s in only[:6]+moved[:6]: print('  with',s,new[(w,s)][1:],'\n  without',old[(w,s)][1:])
    for s in gone[:4]: print('  gone',s,old[(w,s)][1:])
    bad+=len(only)
sys.exit(bad>0)

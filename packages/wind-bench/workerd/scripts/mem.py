import re,sys,collections
log,a,b=sys.argv[1:4]; n=int(sys.argv[4]) if len(sys.argv)>4 else 14
m=collections.defaultdict(dict)
for l in open(log,errors='replace'):
    if l.startswith('RESULT\t'):
        p=l.split('\t'); x=re.search(r'mem=([\d.]+)MiB',l)
        if x: m[p[3]].setdefault(p[2],[]).append(float(x[1]))
# Octane runs code-load as often as its time allows, so its peak moves from 17 to 76 MiB
# with the same engine and would hide every real change in the sum.
rows=[(max(d[a]),max(d[b]),k) for k,d in m.items() if a in d and b in d and k != "code-load"]
rows.sort(key=lambda r:-abs(r[1]-r[0]))
print(f"{'peak Wasm MiB':34}{a[-12:]:>13}{b[-12:]:>13}")
for x,y,k in rows[:n]: print(f"{k:34}{x:13.1f}{y:13.1f}")
print(f"{'sum':34}{sum(r[0] for r in rows):13.0f}{sum(r[1] for r in rows):13.0f}")

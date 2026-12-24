"""pairs.py LOG BASE OTHER...: medians, and the change of each engine against BASE from pairs that ran on
one machine, of which the middle one counts. 'wins' counts the pairs in which it was faster, so 5/5 is a result and 3/5 is noise."""
import math, re, statistics, sys

log, base, others = sys.argv[1], sys.argv[2], sys.argv[3:]
blocks, cpus = [], {}
for line in open(log, errors="replace"):
    if line.startswith("CPU "):
        blocks.append({})
        cpu = re.sub(r" x\d+ node.*", "", line[4:].strip())
        cpus[cpu] = cpus.get(cpu, 0) + 1
    elif line.startswith("RESULT\t") and blocks:
        parts = line.rstrip("\n").split("\t") + ["", ""]
        engine, kernel, text = parts[2], parts[3], parts[4]
        found = re.findall(r"(\w+): ([\d.]+)(?: \([^)]*\))?(?= ;|$)", text)
        small = 2 if kernel.startswith("js_") else 1 if kernel in ("builtins", "async") or kernel.startswith("n_") else 0
        for name, value in found:
            blocks[-1].setdefault((small, name), {})[engine] = float(value)
        if not found:
            print("FAILED", engine, kernel, text[:200])
gm = lambda xs: math.exp(sum(map(math.log, xs)) / len(xs)) if xs else 0
for small in (0, 2, 1):
    names = []
    for block in blocks:
        for key in block:
            if key[0] == small and key[1] not in names:
                names.append(key[1])
    if not names:
        continue
    print(f"{('score, more is better', 'ns, less is better', 'JetStream, ms, less')[small]:<22}" + "".join(f"{e:>13}" for e in [base, *others]) + "".join(f"{e[-12:]:>14}{'wins':>6}" for e in others))
    total = {e: [] for e in others}
    column = {e: [] for e in [base, *others]}
    rows = []
    for name in names:
        runs = [b[(small, name)] for b in blocks if (small, name) in b]
        med = {e: statistics.median([r[e] for r in runs if e in r]) if any(e in r for r in runs) else None for e in [base, *others]}
        if all(med.values()):
            for e in med:
                column[e].append(med[e])
        tail, change = "", 0
        for e in others:
            ratios = [(r[base] / r[e] if small else r[e] / r[base]) for r in runs if r.get(base) and r.get(e)]
            if not ratios:
                tail += f"{'-':>20}"
                continue
            change = statistics.median(ratios)  # one disturbed run may be off by 100%
            total[e].append(change)
            tail += f"{(change - 1) * 100:>+13.1f}%{sum(x > 1 for x in ratios):>4}/{len(ratios)}"
        rows.append((change, f"{name:<22}" + "".join(f"{med[e]:>13.0f}" if med[e] else f"{'-':>13}" for e in [base, *others]) + tail))
    for _, row in sorted(rows, key=lambda r: -r[0]) if small else rows:
        print(row)
    print(f"{'geometric mean':<22}" + "".join(f"{gm(column[e]):>13.0f}" for e in [base, *others]) + "".join(f"{(gm(total[e]) - 1) * 100:>+13.1f}%{'':>6}" for e in others))
print("machines:", ", ".join(f"{n}x {c}" for c, n in cpus.items()))

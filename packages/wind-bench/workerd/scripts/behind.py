"""behind.py LOG ENGINE RIVAL: every benchmark where ENGINE@warm or ENGINE is slower than RIVAL.
Needs a run with all three names, so that each comparison comes from one machine."""
import re,sys,statistics as st
log,W,R=sys.argv[1:4]; b=[]
for l in open(log,errors='replace'):
    if l.startswith('CPU '): b.append({})
    p=l.rstrip('\n').split('\t')
    if len(p)>=5 and p[0]=='RESULT' and b:
        s='js' if p[3].startswith('js_') else 'small' if (p[3]=='builtins' or p[3].startswith('n_')) else 'octane'
        for n,v in re.findall(r'(\w+): ([\d.]+)(?: \([^)]*\))?(?= ;|$)',p[4]): b[-1].setdefault((s,n),{})[p[2]]=float(v)
tot=0
for s in('octane','js','small'):
    r=[]
    for k in {k for x in b for k in x if k[0]==s}:
        c=[x[k] for x in b if k in x and {W,W+'@warm',R}<=set(x[k])]
        if c:
            q=lambda e:st.median((x[e]/x[R] if s=='octane' else x[R]/x[e]) for x in c if x[R]>0 and x[e]>0)
            r.append((q(W+'@warm'),q(W),k[1]))
    r.sort(); warm=[x for x in r if x[0]<1]; tot+=len(warm)
    print('## %s: %d of %d behind when warm, %d in a new process'%(s,len(warm),len(r),sum(x[1]<1 for x in r)))
    for lo,hi in((0,.6),(.6,.8),(.8,.95),(.95,1)):
        g=[x for x in warm if lo<=x[0]<hi]
        if g: print('  %.2f to %.2f (%d): %s'%(lo,hi,len(g),', '.join('%s %.2f'%(x[2],x[0]) for x in g)))
print('behind when warm:',tot)

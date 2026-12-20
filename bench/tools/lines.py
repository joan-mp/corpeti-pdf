"""Source lines by time, on one core.
usage: lines.py FILE PAGE SIZE [N]   (needs the build with symbols)"""
import os
import subprocess,collections,sys
S=os.path.expanduser('~/projects/corpeti-bench/work/'); B=S+'prof/release/corpeti'; import os
subprocess.run(['taskset','-c','0','perf','record','-F','2000','-o',S+'m.data',B,'render',sys.argv[1],sys.argv[2],S+'x.ppm',sys.argv[3]],capture_output=True,env=dict(os.environ,RAYON_NUM_THREADS='1'))
o=subprocess.run(['perf','script','-i',S+'m.data','-F','ip,sym,symoff','--no-demangle'],capture_output=True,text=True).stdout
syms=collections.defaultdict(list)
for l in subprocess.run(['nm',B],capture_output=True,text=True).stdout.splitlines():
    p=l.split()
    if len(p)==3: syms[p[2]].append(int(p[0],16))
a=collections.Counter(); other=collections.Counter()
for l in o.splitlines():
    p=l.split(None,1)
    if len(p)<2: continue
    s,_,off=p[1].strip().rpartition('+')
    if s in syms: a[syms[s][0]+int(off,16)]+=1
    else: other[s or p[1]]+=1
n=sum(a.values())+sum(other.values()); t=list(a); L={}; cur=None
for k in range(0,len(t),500):
    for l in subprocess.run(['addr2line','-a','-i','-f','-C','-e',B]+[hex(v) for v in t[k:k+500]],capture_output=True,text=True).stdout.splitlines():
        if l.startswith('0x'): cur=int(l,16); L[cur]=[]
        else: L[cur].append(l)
c=collections.Counter()
for v,k in a.items():
    ls=L[v]; own=[ls[i+1] for i in range(0,len(ls)-1,2) if '/crates/' in ls[i+1] and 'simd.rs' not in ls[i+1]]
    c[own[0].split('/src/')[-1].split(' (')[0] if own else ls[0][:60]]+=k
for k,v in (c+other).most_common(int(sys.argv[4]) if len(sys.argv)>4 else 30): print(f'{100*v/n:5.1f}%  {k}')

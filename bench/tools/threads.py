"""The busiest threads over time and what they do.
usage: threads.py FILE PAGE SIZE STEP_MS   (needs the build with symbols, see HANDOFF)"""
import os
import subprocess,collections,sys
S=os.path.expanduser('~/projects/corpeti-bench/work/'); B=S+'prof/release/corpeti'
subprocess.run(['perf','record','-F','5000','-o',S+'w.data',B,'render',sys.argv[1],sys.argv[2],S+'x.ppm',sys.argv[3]],capture_output=True)
o=subprocess.run(['perf','script','-i',S+'w.data','-F','comm,tid,time,ip,sym'],capture_output=True,text=True).stdout
R=[]
import re
for l in o.splitlines():
    m=re.match(r'\s*(.+?)\s+(\d+)\s+([\d.]+):\s+(\w+)\s+(.*)',l)
    if m: R.append((int(m[2]),float(m[3]),m[5].split('corpeti_core::')[-1][:38],m[1]))
t0=min(r[1] for r in R); step=float(sys.argv[4])/1000
main=min(r[0] for r in R); tot=collections.Counter(r[0] for r in R); g=collections.defaultdict(collections.Counter); w=collections.defaultdict(collections.Counter); names={r[0]:r[3] for r in R}
for t,s,f,c in R: b=int((s-t0)/step); g[b][t]+=1; w[t][f]+=1
for t,n in tot.most_common(8): print(t,names[t],'MAIN' if t==main else '',n,'samples',[(k,f'{100*v//n}%') for k,v in w[t].most_common(5)])
for b in sorted(g): print(f'{b*step*1000:5.0f}',' '.join(f'{t%1000:03}:{100*n/5000/step:3.0f}' for t,n in g[b].most_common(9)),'| sum',f'{sum(g[b].values())/5000/step:.1f}')

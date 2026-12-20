"""User time of the main thread by function, over N runs of page 1.
usage: main_thread.py FILE SIZE N   (needs the build with symbols)"""
import os
import subprocess,collections,sys,re
S=os.path.expanduser('~/projects/corpeti-bench/work/'); B=S+'prof/release/corpeti'; n=int(sys.argv[3])
subprocess.run(['perf','record','-q','-F','25000','-o',S+'mp.data','--','bash','-c',f'for i in $(seq {n}); do {B} render {sys.argv[1]} 1 {S}x.ppm {sys.argv[2]}; done'],capture_output=True)
o=subprocess.run(['perf','script','-i',S+'mp.data','--comm','corpeti','-F','pid,tid,period,ip,sym'],capture_output=True,text=True).stdout
c=collections.Counter(); w=0
for l in o.splitlines():
    m=re.match(r'\s*(\d+)/(\d+)\s+(\d+)\s+\w+\s*(.*)',l)
    if not m: continue
    if m[1]==m[2]: c[m[4].split('corpeti_core::')[-1][:60]]+=int(m[3])
    else: w+=int(m[3])
t=sum(c.values()); print(f'main {t/n/1e6:.2f} M cycles a run, others {w/n/1e6:.2f}')
for k,v in c.most_common(22): print(f'{v/n/1e3:8.0f} k  {k}')

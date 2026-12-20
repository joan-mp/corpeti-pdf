"""The arena's 15 speed tests by its protocol, 5 runs each, into WORK/lb/ours.json.
usage: arena_round.py, then arena_board.py and arena_total.py"""
import os
import subprocess,re,statistics,json,sys
R=os.path.expanduser('~/projects/corpeti-bench/arena-round/singularidad_'); S=os.path.expanduser('~/projects/corpeti-bench/work/lb/')
P=[('fractal',1),('gigapixel',1),('abismo',1),('malla',1),('infinito',1),('infinito',982335),('infinito',999999),('babel',1),('babel',2),('oraculo',1),('firmamento',1),('enigma',1),('guiones',1),('ovillo',1),('cebolla',1)]
out={}
for n,p in P:
    t=[];c=[];m=[]
    for i in range(5):
        r=subprocess.run(['/usr/bin/time','-f','T %U %S %M',os.path.expanduser('~/projects/corpeti-pdf/target/release/corpeti'),'arena',f'{R}{n}.pdf','1000',f'{S}{n}_{p}',str(p)],capture_output=True,text=True)
        if i==0 and n=='fractal': print(r.stdout[:400],r.stderr[:300])
        s=r.stdout+r.stderr; u=re.search(r'T ([\d.]+) ([\d.]+) (\d+)',s)
        nums=[json.loads(l) if l.startswith('{') else l for l in s.splitlines()]
        t.append(s); c.append(float(u[1])+float(u[2])); m.append(int(u[3])/1024)
    out[f'{n}:{p}']=dict(raw=t,cpu=statistics.median(c),mb=statistics.median(m))
json.dump(out,open(S+'ours.json','w')); print(out['babel:2']['raw'][0])

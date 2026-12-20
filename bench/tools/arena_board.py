"""What arena_round.py measured, next to the arena's published results (arena-v2/docs/datos.js)."""
import json,statistics,glob,os
import numpy as np
L=os.path.expanduser('~/projects/corpeti-bench/work/lb/')
t=open(os.path.expanduser('~/projects/corpeti-bench/arena-v2/docs/datos.js')).read(); d=json.loads(t[t.index('{'):t.rindex('}')+1]); R=d['resultados']
O=json.load(open(L+'ours.json')); 
def ppm(f):
    b=open(f,'rb').read(); p=b.split(b'\n',3); w,h=map(int,p[1].split()); return np.frombuffer(p[3],np.uint8)[:w*h*3].reshape(h,w,3).astype(np.int16)
P=[(p['id'],s['id'],s['pagina']) for p in d['pruebas'] for s in p['sesiones']]
readers=[l for l in d['lectores']]
wins=0; rows=[]; ratio=[]
for p,s,n in P:
    o=O[f'{p}:{n}']; T=[]
    for raw in o['raw']:
        j=[json.loads(x) for x in raw.splitlines() if x.startswith('{')]; e=[x for x in j if 'error' in x]; assert not e,e
        T.append(sum(x['s'] for x in j if 's' in x))
    me=statistics.median(T)*1e3
    v=sorted(((R[f"{l['id']}:{p}:{s}"]['abrir'] or 0)+R[f"{l['id']}:{p}:{s}"]['pagina'],l['nombre'].split(' (')[0],R[f"{l['id']}:{p}:{s}"]) for l in readers if f"{l['id']}:{p}:{s}" in R and R[f"{l['id']}:{p}:{s}"]['clase']=='ok' and R[f"{l['id']}:{p}:{s}"]['pagina'] is not None and R[f"{l['id']}:{p}:{s}"]['clase_abrir']=='ok')
    place=1+sum(1 for x in v if x[0]*1e3<me)
    f=glob.glob(os.path.expanduser(f'~/projects/corpeti-bench/gen-round/**/referencia_{p}_p{n}.ppm'),recursive=True); dif=''
    if f:
        g=[x for x in glob.glob(L+f'{p}_{n}*') if x.endswith('.ppm')]; dif=f'{np.abs(ppm(g[0])-ppm(f[0])).mean():.3f}'
    rows.append((p,n,me,place,len(v)+1)); ratio.append(me/v[0][0]/1e3)
    print(f"{p}:{n:<7} ours {me:8.1f} ms  place {place}/{len(v)+1}  cpu {o['cpu']:.2f} mem {o['mb']:.0f} off {dif or '-':>6} | "+'; '.join(f"{n_} {x*1e3:.1f} (cpu {r['cpu']}, {r['rss_mb']:.0f} MB, dif {r['dif']})" for x,n_,r in v[:3]))
print('geometric mean vs best',np.exp(np.mean(np.log(ratio))))
tot={}
for l in readers:
    k=[R.get(f"{l['id']}:{p}:{s}") for p,s,_ in P]
    if all(x and x['clase']=='ok' for x in k): tot[l['nombre']]=[((x['abrir'] or 0)+x['pagina'])*1e3 for x in k]
tot['Corpeti']=[r[2] for r in rows]
b=np.array(list(tot.values())).min(0)
for n,v in sorted(tot.items(),key=lambda x:sum(x[1])): print(f'{n:42} total {sum(v)/1e3:8.2f} s  typical {np.exp(np.mean(np.log(np.array(v)/b))):6.2f}x the best  first in {sum(a<=c for a,c in zip(v,b))}')
print([f'{x[0]}:{x[1]}' for x in rows]); [print(n,[round(x,1) for x in v]) for n,v in tot.items()]

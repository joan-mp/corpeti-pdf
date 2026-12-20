# This reader in the arena's own tests of conformance, stability and
# interactivity: arena_v2.py conf|hostil|inter. ARENA is a checkout of it with
# `conforme.py todos`, `hostil.py todos` and `generar.py pergamino` run there,
# and the page abismo in out/; BIN the reader.
import sys,os,collections
A=os.environ.get('ARENA',os.path.expanduser('~/projects/corpeti-bench/arena-v2')); B=os.environ.get('BIN',os.path.expanduser('~/projects/corpeti-pdf/target/release/corpeti'))
sys.path[:0]=[A+'/medir',A]
import arena
def cmd(l,f,p,pags): return [B,'arena',f,str(arena.LADO),p,*map(str,pags)]
def huella(pg):
    t=0
    for d in os.listdir('/proc'):
        if d.isdigit():
            try:
                if os.getpgid(int(d))==pg: t+=int(open(f'/proc/{d}/statm').read().split()[1])*4096
            except (OSError,ValueError): pass
    return t
arena.comando=cmd; arena.huella_grupo=huella; arena.maquina=lambda:'local'
import estabilidad as E
if sys.argv[1]=='conf':
    import conformidad as C
    c=collections.Counter()
    for n,(cat,d,obj,_) in C.importar_pruebas().items():
        r=C.una('corpeti',n,obj,f'{A}/out/conforme/{n}.pdf',30); c[r['clase']]+=1
        if r['clase']!='bien' or r['dif']>2: print(f"{n:20} {r['clase']:10} dif {r['dif']} got {r['medio']} want {r['objetivo']} | {cat}: {d[:110]} {r['stderr'][-1:]}")
    print(dict(c))
elif sys.argv[1]=='hostil':
    c=collections.Counter(); H=f'{A}/out/hostil/'
    for n in E.importar_casos():
        r=E.una('corpeti',n,H+n+'.pdf',45,False); c[r['estado']]+=1
        print(f"{n:20} {r['estado']:8} {r['senal'] or '':8} {r['real']:7.2f} s cpu {r['cpu']:.2f} {r["rss_mb"]:7.1f} GB {(r['stderr'] or [''])[-1][:90]}",flush=True)
    f=collections.Counter(); slow=[]
    for n in sorted(os.listdir(H+'fuzz')):
        e,s,t,cpu,m,err=E.ejecutar(cmd('',H+'fuzz/'+n,'/tmp/estab_fuzz',[1]),45); f[e]+=1; slow.append((t,n,m*1024))
        if e!='aguanta' or any('panick' in x for x in err): print(n,e,s,err[:2])
    print('cases',dict(c),'fuzz',dict(f),'slowest',sorted(slow)[-2:])
else:
    import interactividad as I
    I.arena=arena; R=[I.medir_lector('corpeti',120) for _ in range(5)]
    import statistics as st
    r=dict(R[0]); 
    for k in ('scroll_ms','salto_ms','zoom_ms','gigante_ms','zoom1000_ms','abrir'): r[k]=st.median(x[k] for x in R)
    print({k:v for k,v in r.items() if k.endswith('ms') or k.endswith('estado')}); print(I.puntuar(r))

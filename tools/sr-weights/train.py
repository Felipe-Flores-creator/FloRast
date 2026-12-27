# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Reentrena las redes de 5 y 10 m de FloRast con escenas reales de Sentinel-2.

Cada escena se baja con FloRast (super_resolve a 10 m: las bandas de 10 m originales y las de 20 m
recuperables por promedio). Se empeora a propósito (promedio de 2 x 2 o 4 x 4), la red la reconstruye
y se compara con la real (protocolo de Wald). La pérdida suma el error de las bandas y el de los
índices (NDVI, GNDVI, SAVI; o NBR, NDMI, NDRE, MNDWI), sin agua ni sombras.

    A: rojo, verde, azul e infrarrojo, 10 m -> 5 m   (florast_rgbn_x2), parte de SEN2SRLite x4
    B: borde rojo y SWIR,         20 m -> 10 m       (florast_rswir_x2), parte de SEN2SRLite x2
    C: borde rojo y SWIR,         20 m -> 5 m        (florast_rswir_x4), parte de SEN2SRLite x2

Uso (PyTorch para CPU, numpy, rasterio, safetensors; ~1 GB de RAM; con --bajar, ~1 GB de descarga):
    python train.py --bajar CARPETA
    python train.py A 2500 24 salida.st CARPETA 6e-4 [pesos_de_partida.st]
    Los .st que resultan se copian, sin cambios, a crates/florast-sr/models.

Antes, convert.py sobre Reference_RSWIR_x2 deja sen2srlite_rswir_x2.safetensors en models/ (ya no va en
el repositorio). Antes, convert.py sobre Reference_RSWIR_x2 deja sen2srlite_rswir_x2.safetensors en models/ (ya no
va en el repositorio). Lo usado en 2026-12-20: A 4000 + 2500 pasos, B 4000 (mejor punto a los ~600), C 6000 + 832, con
lotes de 8 recortes de 192 píxeles. Escenas de prueba (nunca entrenadas): Viña del Mar, O'Higgins,
Santiago, Lautaro, Maipú y Quillota.
"""
import sys,glob,os,time,math,numpy as np,torch,torch.nn as nn,torch.nn.functional as F,rasterio
from safetensors.numpy import load_file,save_file
V="{0}-01-01T00:00:00Z/{0}-03-20T23:59:59Z"; I="{0}-06-01T00:00:00Z/{0}-08-31T23:59:59Z"; PRIM="{0}-10-01T00:00:00Z/{0}-11-30T23:59:59Z"
down=lambda a,f:F.avg_pool2d(a,f)
bil=lambda a,f:F.interpolate(a,scale_factor=f,mode="bilinear")
near=lambda a,f:a.repeat_interleave(f,2).repeat_interleave(f,3)
def cons(fine,co,f):
    for i in range(3):
        e=co-down(fine,f); fine=fine+(bil(e,f) if i<2 else near(e,f))
    return fine
class Span(nn.Module):
    def __init__(s,ci,co,up,f=24):
        super().__init__(); s.up_=up; c=lambda a,b:nn.Conv2d(a,b,3,padding=1)
        s.conv_1=c(ci,f); s.first=nn.ModuleDict({k:c(f,f) for k in("c1","c2","c3")}); s.last=nn.ModuleDict({k:c(f,f) for k in("c1","c2","c3")})
        s.conv_2=c(f,f); s.conv_cat=nn.Conv2d(4*f,f,1); s.up=c(f,co*up*up)
    def blk(s,b,x):
        a1=F.silu(b["c1"](x)); o=b["c3"](F.silu(b["c2"](a1))); return (o+x)*(torch.sigmoid(o)-.5),a1
    def forward(s,x):
        f=s.conv_1(x); b1,_=s.blk(s.first,f); b6,a6=s.blk(s.last,f); n=s.conv_2(b6)
        y=s.up(s.conv_cat(torch.cat([f,n,b1,a6],1))); return F.pixel_shuffle(y,s.up_) if s.up_>1 else y
def st(f): return {k:torch.tensor(v) for k,v in load_file(f).items()}
def site(p):
    with rasterio.open(p) as d: a=np.stack([d.read(i+1)*d.scales[i]+d.offsets[i] for i in range(10)])
    h,w=[v//32*32 for v in a.shape[1:]]; a=torch.tensor(a[:,:h,:w]).float().clamp(0,2)[None]
    return a[:,[2,1,0,6]],down(a[:,[3,4,5,7,8,9]],2)      # R G B N a 10 m ; B05 B06 B07 B8A B11 B12 a 20 m
nd=lambda a,b:(a-b)/(a+b).clamp(min=.02)
def idx10(r): r=r.clamp(min=0); return torch.stack([nd(r[:,3],r[:,0]),nd(r[:,3],r[:,1]),1.5*(r[:,3]-r[:,0])/(r[:,3]+r[:,0]+.5)],1)
def idx20(n,g,s): s=s.clamp(min=0); return torch.stack([nd(n,s[:,5]),nd(n,s[:,4]),nd(n,s[:,0]),nd(g,s[:,4])],1)   # nbr ndmi ndre mndwi
BGRN=[2,1,0,3]

# Escenas (centro, fechas): tr_ entrena, va_ controla. Las de prueba no están aquí.
L={ # nombre:(lon,lat,fechas) centro
"tr_penco_fuego":(-72.95,-36.74,"2026-01-22T00:00:00Z/2026-03-20T23:59:59Z"),"tr_stajuana_fuego":(-72.93,-37.20,"2023-02-10T00:00:00Z/2023-04-15T23:59:59Z"),
"tr_concepcion":(-73.04,-36.82,V.format(2025)),"tr_temuco":(-72.60,-38.74,V.format(2026)),"tr_chillan":(-72.10,-36.61,V.format(2026)),
"tr_losangeles":(-72.35,-37.47,PRIM.format(2025)),"tr_talca":(-71.66,-35.43,V.format(2025)),"tr_curico":(-71.23,-34.98,PRIM.format(2025)),
"tr_serena":(-71.22,-29.91,V.format(2026)),"tr_ovalle":(-71.20,-30.60,PRIM.format(2025)),"tr_copiapo":(-70.33,-27.37,V.format(2025)),
"tr_antofagasta":(-70.39,-23.65,V.format(2025)),"tr_calama":(-68.93,-22.46,V.format(2025)),"tr_osorno":(-73.13,-40.57,V.format(2026)),
"tr_ptomontt":(-72.94,-41.46,V.format(2025)),"tr_coyhaique":(-72.07,-45.57,V.format(2025)),"tr_villarrica":(-71.95,-39.30,V.format(2026)),
"tr_mendoza":(-68.80,-33.05,V.format(2026)),"tr_cordoba":(-63.60,-32.60,V.format(2026)),"tr_rosario":(-60.70,-32.95,V.format(2026)),
"tr_matogrosso":(-55.70,-12.55,I.format(2025)),"tr_saopaulo":(-46.80,-23.50,I.format(2025)),"tr_lima":(-76.90,-12.15,V.format(2025)),
"tr_valencia_es":(-0.40,39.40,I.format(2025)),"tr_madrid":(-3.70,40.35,I.format(2025)),"tr_cordoba_es":(-4.80,37.85,I.format(2025)),
"tr_iowa":(-93.60,42.00,I.format(2025)),"tr_california":(-119.80,36.70,I.format(2025)),"tr_losangeles_us_fuego":(-118.55,34.07,"2025-01-20T00:00:00Z/2025-03-31T23:59:59Z"),
"tr_paris":(2.50,48.80,I.format(2025)),"tr_kenia":(36.95,-0.50,V.format(2025)),"tr_mexico":(-99.10,19.35,V.format(2025)),
"va_molina":(-71.28,-35.12,V.format(2026)),"va_valdivia":(-73.20,-39.83,V.format(2026)),"va_nacimiento_fuego":(-72.80,-37.55,"2023-02-10T00:00:00Z/2023-04-15T23:59:59Z"),"va_rancagua":(-70.74,-34.17,V.format(2026)),
}


def bajar(carpeta):
    import florast
    os.makedirs(carpeta, exist_ok=True)
    for n, (x, y, d) in L.items():
        out = f"{carpeta}/{n}.tif"
        if not os.path.exists(out):
            florast.super_resolve(out, resolution=10, bbox=(x - .033, y - .027, x + .033, y + .027), datetime=d,
                                  engine=florast.Engine(memory_mib=384)).result()
            print(n, flush=True)


AQUI = os.path.dirname(os.path.abspath(__file__))
if sys.argv[1] == "--bajar":
    bajar(sys.argv[2])
    sys.exit()

task,iters,fch,out,DS=sys.argv[1],int(sys.argv[2]),int(sys.argv[3]),sys.argv[4],sys.argv[5]
torch.manual_seed(1); np.random.seed(1); torch.set_num_threads(10)
M=os.path.join(AQUI, "..", "..", "crates", "florast-sr", "models") + "/"
if task=="A": net=Span(4,4,2,fch)
elif task=="B": net=Span(10,6,1,fch)
else: net=Span(10,6,2,fch)
if fch==24:
    if task=="A":
        w=st(M+"sen2srlite_rgbn_x4.safetensors")
        for k in("up.weight","up.bias"):
            v=w[k]; v=v.reshape(4,4,4,*v.shape[1:]).reshape(4,2,2,2,2,*v.shape[1:]).mean((2,4)); w[k]=v.reshape(16,*v.shape[3:])
    else:
        w=st(M+"sen2srlite_rswir_x2.safetensors")  # convert.py sobre Reference_RSWIR_x2/model.safetensor
        if task=="C":
            for k in("up.weight","up.bias"): w[k]=w[k].repeat_interleave(4,0)
    net.load_state_dict(w)
def prep(ten,sw):
    if task=="A": return down(ten,2),None,ten
    if task=="B":
        t=down(ten,2); s=down(sw,2); return t,s,sw
    return down(ten,4),down(sw,4),sw
def run(a,s):
    if task=="A": return cons(net(a).clamp(min=0),a,2)
    x=torch.cat([bil(s,2),a[:,BGRN]],1); y=net(x).clamp(min=0); return cons(y,s,2 if task=="B" else 4)
def index(a,ten,y):
    if task=="A": return idx10(y)
    t=down(ten,2); return idx20(t[:,3],t[:,1],y)      # 10 m reales llevados a 20 m
pk=lambda p:tuple((z*1e4).round().to(torch.int16) for z in site(p)); up=lambda z:z.float()/1e4
tr=[pk(p) for p in sorted(glob.glob(DS+"/tr_*.tif"))]; va=[pk(p) for p in sorted(glob.glob(DS+"/va_*.tif"))]
def ok(a,ten,y): return ((ten[:,3:] if task=="A" else down(ten,2)[:,3:])>.05).float()
def evalua():
    e=[]
    with torch.no_grad():
        for ten,sw in va:
            ten,sw=up(ten),up(sw)
            a,s,y=prep(ten,sw); o=run(a,s); e.append((float((o-y)[:,:,16:-16,16:-16].pow(2).mean().sqrt()),float((((index(a,ten,o)-index(a,ten,y))*ok(a,ten,y))[:,:,16:-16,16:-16].pow(2).mean()).sqrt())))
    e=np.array(e); return e[:,0].mean(),e[:,1].mean()
if len(sys.argv)>7: net.load_state_dict(st(sys.argv[7]))
print(task,fch,"inicio",evalua(),flush=True)
opt=torch.optim.Adam(net.parameters(),float(sys.argv[6])); N=192; B=8; t0=time.time(); best=9
sch=torch.optim.lr_scheduler.OneCycleLR(opt,max_lr=opt.param_groups[0]["lr"],total_steps=iters,pct_start=.05)
for it in range(1,iters+1):
    T,Sx=[],[]
    for _ in range(B):
        ten,sw=tr[np.random.randint(len(tr))]; r=np.random.randint((sw.shape[2]-N//2)//4+1)*4; c=np.random.randint((sw.shape[3]-N//2)//4+1)*4
        a,b=ten[:,:,2*r:2*r+N,2*c:2*c+N],sw[:,:,r:r+N//2,c:c+N//2]; k=np.random.randint(4); g=np.random.uniform(.85,1.15)
        a,b=[torch.rot90(up(z),k,(2,3))*g for z in(a,b)]
        if np.random.rand()<.5: a,b=a.flip(3),b.flip(3)
        T.append(a);Sx.append(b)
    ten,sw=torch.cat(T),torch.cat(Sx); a,s,y=prep(ten,sw); o=run(a,s); m=8
    cr=lambda z:z[:,:,m:-m,m:-m]
    ch=lambda d:(d*d+1e-6).sqrt().mean()
    loss=3*ch(cr(o-y))+ch(cr((index(a,ten,o)-index(a,ten,y))*ok(a,ten,y)))
    opt.zero_grad(); loss.backward(); nn.utils.clip_grad_norm_(net.parameters(),1.); opt.step(); sch.step()
    if it%max(iters//12,1)==0:
        e=evalua(); print(it,f"{time.time()-t0:.0f}s",e,flush=True)
        if e[1]+e[0]<best: best=e[1]+e[0]; save_file({k:np.ascontiguousarray(v.detach().numpy()) for k,v in net.state_dict().items()},out)

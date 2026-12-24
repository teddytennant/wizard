import csv, io, json, random, subprocess, sys
from parse import parse
from ledger import balances
rng=random.Random(81234)
records=[]
totals={}
for i in range(90):
    name=rng.choice(['x',' two ','a,b','he"llo','あ'])
    cents=rng.randrange(-10**30,10**30) if i%4 else -3
    b=io.StringIO()
    csv.writer(b).writerow([i,name,('-' if cents<0 else '+')+str(abs(cents)//100)+'.%02d'%(abs(cents)%100)])
    line=b.getvalue().rstrip('\r\n')
    assert parse(line)==(str(i),name,cents)
    totals[name]=totals.get(name,0)+cents
    records.extend([line,line])
rng.shuffle(records)
assert balances(iter(records))==totals
assert balances(['k,b,+01.00','k,b,1.00','j,b,-1.00'])=={'b':0}
def cli(lines):
    return subprocess.run([sys.executable,'cli.py'],input='\n'.join(lines),capture_output=True,text=True)
p=cli(records)
assert p.returncode==0 and json.loads(p.stdout)==totals
for line in [',b,1.00','i,,1.00','i,b,1.00,','i,"abc"d,1.00','i,b,１.00','i,b,NaN','i,b,1.0','i,b,1.00 ','i,b,1e2']:
    try: parse(line)
    except ValueError: pass
    else: raise AssertionError(line)
for line in ['i,b,1.01','i,c,1.00','bad']:
    lines=['i,b,1.00',line]
    try: balances(lines)
    except ValueError: pass
    else: raise AssertionError(lines)
    p=cli(lines)
    assert (p.returncode,p.stdout,p.stderr)==(2,'','invalid\n')
open("_passed", "w").close()

from tags import Reader

def exercise(cases):
    raw = bytearray(); events = []
    for body, end, result in cases:
        start = len(raw)
        if isinstance(result,bytes):  # raw prefix preceding the error
            assert body.startswith(result)
            result = start + len(result)
        raw.extend(body+end)
        events.append((len(raw)+int(not end),(start,result)))
    data = bytes(raw)
    for width in (1,2,7,35,len(data)+1):
        r = Reader(); j = 0
        for i in range(0,len(data),width):
            part = data[i:i+width]; want = []
            while j<len(events) and events[j][0]<=i+len(part):
                want.append(events[j][1]); j += 1
            assert r.feed(part) == want and r.feed(b'') == []
        assert r.finish() == [x for _,x in events[j:]] and r.finish() == []
lf,cr,join = b'\n',b'\r\n',b'\\\n'
a = 'Straße='.encode(); b = b'e\xcc\x81='
rows = [(a+b';STRASSE=x',lf,a+b';'),(b+b';'+join+b'\\u00c9=z',cr,b+b';'),
        (b' A = ;z=',lf,{' a ':' ','z':''}),(b'x=1;=2',cr,b'x=1;'),
        (b'x=\r'+join,lf,{'x':'\r'}),(b'x=\\u003b\\u003d',cr,{'x':';='}),
        (b'=',lf,b''),(b'',cr,b''),(b'k=v;bad;z=z',lf,b'k=v;'),
        (a+b';',lf,a+b';'),(a+b';x=y=z',cr,a+b';'),
        (b'k=\r\r',cr,{'k':'\r\r'}),(b'k=\\\\',lf,{'k':'\\'}),
        (b'x=\\\\'+join+b'x',lf,{'x':'\\x'}),
        (b'k=\\u005cn;\\;=\\=\\;\\n',lf,{'k':r'\n',';':'=;\n'})]
for bad in [b'\\u',b'\\z',b'\\u+000',b'\\ud800\\u0000',b'\\udfff',b'\\uD800\\x']:
    rows.append((b'bad;'+a+bad,lf,b'bad;'+a))
for bad in [b'\\t',b'\\U00000041',b'\\u00\\n',b'\\uD800\\uDBFF',b'\\ud800x\\udc01']:
    rows.append((a+join+bad,lf,a+join))
for bad in [b'\xe2\x80',b'\xed\xa0\x80',b'\x80',b'\xf0'+join+b'\x90x']:
    rows.append((b'\\z;'+a+join+bad,cr,b'\\z;'+a+join))
text = b+b'\\uD83d\\uDE80;'+a+'雪🍵'.encode()
for i in range(len(text)+1):
    if not text[:i].endswith(b'\\'):
        rows.append((text[:i]+b'\\\r\n'+text[i:],cr,{'é':'🚀','strasse':'雪🍵'}))
exercise(rows+[(join,b'',b'')])
exercise([(b'k=\\u0000'+join+b'\\uD800\\uDC00\r',b'',{'k':'\x00\U00010000\r'})])
exercise([(b'x=y'+join,b'',{'x':'y'})]); exercise([(a+b'\\',b'',a)])
exercise([(b'x='+b'a'*75000,lf,{'x':'a'*75000})])
open("_passed", "w").close()

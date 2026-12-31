import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor

RUN = Path(__file__).resolve().with_name('tend-once')
WORK = """import sys,json,time
with open('count','a') as f:f.write('1')
time.sleep(.05)
data=sys.stdin.read()
if data=='blocked':print('UserPromptSubmit operation blocked by hook')
elif data=='fail':sys.exit(4)
else:print(json.dumps(dict(ok=True,result=data)))
"""

class Once(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.root = Path(d.name)
        self.snapshot = self.root/'input'
        self.snapshot.write_text('a')

    def invoke(self, task='id', revision='r', step='s', fresh=False):
        args = [sys.executable,str(RUN),'--task',task,'--step',step,
                '--revision',revision,'--input','input']
        if fresh:
            args.append('--fresh')
        return subprocess.run(args+['--',sys.executable,'-c',WORK],
                              cwd=self.root, env=dict(os.environ,HOME=str(self.root),
                              USERPROFILE=str(self.root)),capture_output=True,timeout=15)

    def count(self):
        return len((self.root/'count').read_bytes())

    def test_concurrency(self):
        with ThreadPoolExecutor(6) as pool:
            responses=list(pool.map(self.invoke,['same']*6))
        self.assertTrue(all(x.returncode==0 and json.loads(x.stdout)['result']=='a' for x in responses))
        self.assertEqual(self.count(),1)
        self.assertEqual(sum(b'reused' in x.stderr for x in responses),5)

    def test_distinct_and_explicit(self):
        for args in [{},{'task':'other'},{'step':'other'},{'revision':'changed'},{'fresh':True}]:
            self.assertEqual(self.invoke(**args).returncode,0)
        self.snapshot.write_text('b')
        self.assertEqual(json.loads(self.invoke().stdout)['result'],'b')
        self.assertEqual(self.count(),6)

    def test_failure_and_false_success(self):
        for marker in ('fail','blocked'):
            self.snapshot.write_text(marker)
            for _ in range(3):
                self.assertNotEqual(self.invoke().returncode,0)
            self.assertNotEqual(self.invoke(fresh=True).returncode,0)
        self.assertEqual(self.count(),6)

    def test_corrupt(self):
        self.assertEqual(self.invoke().returncode,0)
        import sqlite3
        with sqlite3.connect(next(self.root.rglob('steps.db'))) as db:
            db.execute("update steps set result=x'00'")
        db.close()
        self.assertEqual(self.invoke().returncode,0)
        self.assertEqual(self.count(),2)

    def test_expiry_and_recovery(self):
        import sqlite3
        self.assertEqual(self.invoke().returncode,0)
        db=sqlite3.connect(next(self.root.rglob('steps.db')))
        db.execute('update steps set updated=0')
        db.commit()
        self.assertEqual(self.invoke().returncode,0)
        db.execute("update steps set state=?", (json.dumps(dict(running=True)),))
        db.commit()
        self.assertEqual(self.invoke().returncode,75)
        self.assertEqual(self.invoke(fresh=True).returncode,0)
        self.assertEqual(self.count(),3)
        db.close()


if __name__ == '__main__':
    unittest.main()

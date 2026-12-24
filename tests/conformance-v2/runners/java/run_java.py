"""Compile and run the Java conformance runner with plain javac (no Maven build of the SDK).

Dependencies (lz4-java 1.8.0, zstd-jni 1.5.5-1, gson 2.10.1, as in maven/pom.xml) come from KORE_JAVA_DEPS
(a classpath string) or from ~/.m2. Prints the RESULT lines; exit status is the runner's.
"""
import os, shutil, subprocess, sys, tempfile
from pathlib import Path

here = Path(__file__).resolve().parent
root = here.parent.parent          # tests/conformance-v2
repo = root.parent.parent
m2 = Path.home() / '.m2' / 'repository'
deps = os.environ.get('KORE_JAVA_DEPS') or os.pathsep.join(str(p) for p in [
    m2 / 'org/lz4/lz4-java/1.8.0/lz4-java-1.8.0.jar',
    m2 / 'com/github/luben/zstd-jni/1.5.5-1/zstd-jni-1.5.5-1.jar',
    m2 / 'com/google/code/gson/gson/2.10.1/gson-2.10.1.jar'])
javac, java = shutil.which('javac'), shutil.which('java')
if not (javac and java):
    sys.exit('java/javac not found')
out = tempfile.mkdtemp(prefix='conf-v2-java-')
r = subprocess.run([javac, '-nowarn', '-cp', deps, '-d', out, '-sourcepath', str(repo / 'maven/src/main/java'),
                    str(here / 'ConformanceV2.java')], capture_output=True, text=True)
if r.returncode:
    sys.exit('javac failed:\n' + r.stderr[-800:])
sys.exit(subprocess.run([java, '-Xmx512m', '-cp', out + os.pathsep + deps, 'ConformanceV2', str(root)]).returncode)

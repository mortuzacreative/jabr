function fib(n){ return n < 2 ? n : fib(n-1) + fib(n-2); }
function sieve(n){ const s=new Uint8Array(n+1).fill(1); s[0]=s[1]=0;
  for(let i=2;i*i<=n;i++) if(s[i]) for(let j=i*i;j<=n;j+=i) s[j]=0;
  let c=0; for(let i=0;i<=n;i++) c+=s[i]; return c; }
for (let k=0;k<3;k++){ fib(25); sieve(1000000); } // warm-up JIT
let t=performance.now(), r=fib(32); console.log(`fib ${r} ${(performance.now()-t).toFixed(0)}`);
t=performance.now(); r=sieve(10000000); console.log(`sieve ${r} ${(performance.now()-t).toFixed(0)}`);

public class Bench {
  static int fib(int n){ return n < 2 ? n : fib(n-1) + fib(n-2); }
  static int sieve(int n){ byte[] s=new byte[n+1]; java.util.Arrays.fill(s,(byte)1); s[0]=s[1]=0;
    for(int i=2;(long)i*i<=n;i++) if(s[i]==1) for(int j=i*i;j<=n;j+=i) s[j]=0;
    int c=0; for(int i=0;i<=n;i++) c+=s[i]; return c; }
  public static void main(String[] a){
    for(int k=0;k<3;k++){ fib(25); sieve(1000000); } // warm-up JIT
    long t=System.nanoTime(); int r=fib(32); System.out.println("fib "+r+" "+(System.nanoTime()-t)/1000000);
    t=System.nanoTime(); r=sieve(10000000); System.out.println("sieve "+r+" "+(System.nanoTime()-t)/1000000);
  }
}

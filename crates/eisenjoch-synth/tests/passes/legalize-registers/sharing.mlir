// RUN: opt --technology=../../technologies/xc7 --passes=legalize-registers,canonicalize %s | FileCheck %s

// Both words hold bit 0 of `d`, and what follows them is equal then.
// CHECK-LABEL: hw.module @equal_bits(
// CHECK: hw.instance "a[0]" @
// CHECK: hw.instance "a[1]" @
// CHECK-NOT: "b[0]"
// CHECK: hw.instance "b[1]" @
// CHECK: hw.instance "c" @
// CHECK-NOT: "e"
hw.module @equal_bits(in %clk : !seq.clock, in %d : i3, out q : i6) {
  %0 = comb.extract %d from 0 : (i3) -> i1
  %1 = comb.extract %d from 1 : (i3) -> i1
  %2 = comb.extract %d from 2 : (i3) -> i1
  %3 = comb.concat %1, %0 : i1, i1
  %4 = comb.concat %2, %0 : i1, i1
  %a = seq.firreg %3 clock %clk : i2
  %b = seq.firreg %4 clock %clk : i2
  %5 = comb.extract %a from 0 : (i2) -> i1
  %6 = comb.extract %b from 0 : (i2) -> i1
  %c = seq.firreg %5 clock %clk : i1
  %e = seq.firreg %6 clock %clk : i1
  %7 = comb.concat %a, %b, %c, %e : i2, i2, i1, i1
  hw.output %7 : i6
}

// `r[1]` can start with 1, the value that it loads. `s[1]` starts with 0.
// CHECK-LABEL: hw.module @constant_bits(
// CHECK: hw.instance "r[0]" @
// CHECK-NOT: "r[1]"
// CHECK: hw.instance "s[0]" @
// CHECK: hw.instance "s[1]" @
// CHECK-NOT: hw.instance
hw.module @constant_bits(in %clk : !seq.clock, in %d : i1, out q : i4) {
  %one = hw.constant 1 : i1
  %0 = comb.concat %one, %d : i1, i1
  %r = seq.firreg %0 clock %clk : i2
  %s = seq.firreg %0 clock %clk preset 0 : i2
  %1 = comb.concat %r, %s : i2, i2
  hw.output %1 : i4
}

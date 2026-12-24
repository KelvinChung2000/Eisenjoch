// RUN: opt --passes=recover-memories %s | FileCheck %s

// CHECK-LABEL: hw.module @two_ports(
// CHECK:      [[Q:%.+]] = seq.firmem.read_port %m[%x], clock %clk :
// CHECK-NEXT: seq.firmem.read_port %m[%y], clock %clk :
// CHECK-NEXT: %m = seq.firmem 0, 1, old, port_order : <4 x 8>
// CHECK-NEXT: seq.firmem.write_port %m[%x] = %d, clock %clk enable %a :
// CHECK-NEXT: seq.firmem.write_port %m[%y] = %e, clock %clk enable %b :
// CHECK-NEXT: hw.output [[Q]]
hw.module @two_ports(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %w1 = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %s1 = comb.mux %a, %w1, %m : !hw.array<4xi8>
  %w2 = hw.array_inject %s1[%y], %e : !hw.array<4xi8>, i2
  %s2 = comb.mux %b, %w2, %s1 : !hw.array<4xi8>
  %any = comb.or %b, %a : i1
  %n = comb.mux bin %any, %s2, %m : !hw.array<4xi8>
  %q = hw.array_get %m[%x] : !hw.array<4xi8>, i2
  %r = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @unconditional(
// CHECK-NEXT: [[Q:%.+]] = seq.firmem.read_port %m[%y], clock %clk :
// CHECK-NEXT: %m = seq.firmem 0, 1, old, port_order : <4 x 8>
// CHECK-NEXT: seq.firmem.write_port %m[%x] = %d, clock %clk :
// CHECK-NEXT: hw.output [[Q]]
hw.module @unconditional(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %n = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @exclusive(
// CHECK-NEXT: [[Q:%.+]] = seq.firmem.read_port %m[%y], clock %clk :
// CHECK-NEXT: %m = seq.firmem 0, 1, old, port_order : <4 x 8>
// CHECK-NEXT: seq.firmem.write_port %m[%x] = %d, clock %clk enable %a :
// CHECK:      [[NOT_A:%.+]] = comb.xor %a, %true
// CHECK-NEXT: seq.firmem.write_port %m[%y] = %e, clock %clk enable [[NOT_A]] :
// CHECK-NEXT: hw.output [[Q]]
hw.module @exclusive(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %w1 = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %w2 = hw.array_inject %m[%y], %e : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w1, %w2 : !hw.array<4xi8>
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @write_below_exclusive_writes(
// CHECK-NEXT: [[Q:%.+]] = seq.firmem.read_port %m[%y], clock %clk :
// CHECK-NEXT: %m = seq.firmem 0, 1, old, port_order : <4 x 8>
// CHECK-NEXT: seq.firmem.write_port %m[%x] = %d, clock %clk :
// CHECK-NEXT: seq.firmem.write_port %m[%y] = %d, clock %clk enable %a :
// CHECK:      [[NOT_A:%.+]] = comb.xor %a, %true
// CHECK-NEXT: seq.firmem.write_port %m[%y] = %e, clock %clk enable [[NOT_A]] :
// CHECK-NEXT: hw.output [[Q]]
hw.module @write_below_exclusive_writes(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %w0 = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %w1 = hw.array_inject %w0[%y], %d : !hw.array<4xi8>, i2
  %w2 = hw.array_inject %w0[%y], %e : !hw.array<4xi8>, i2
  %n = comb.mux %a, %w1, %w2 : !hw.array<4xi8>
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @arm_that_only_sometimes_keeps_a_write(
// CHECK-NEXT: [[Q:%.+]] = seq.firmem.read_port %m[%y], clock %clk :
// CHECK-NEXT: %m = seq.firmem 0, 1, old, port_order : <4 x 8>
// CHECK-NEXT: [[A_B:%.+]] = comb.and %a, %b
// CHECK-NEXT: seq.firmem.write_port %m[%x] = %d, clock %clk enable [[A_B]] :
// CHECK-NEXT: [[A_B_AGAIN:%.+]] = comb.and %a, %b
// CHECK-NEXT: seq.firmem.write_port %m[%y] = %e, clock %clk enable [[A_B_AGAIN]] :
// CHECK:      [[NOT_B:%.+]] = comb.xor %b, %true
// CHECK-NEXT: [[A_NOT_B:%.+]] = comb.and %a, [[NOT_B]]
// CHECK-NEXT: seq.firmem.write_port %m[%y] = %d, clock %clk enable [[A_NOT_B]] :
// CHECK:      [[NOT_A:%.+]] = comb.xor %a, %true
// CHECK-NEXT: seq.firmem.write_port %m[%x] = %d, clock %clk enable [[NOT_A]] :
// CHECK-NEXT: hw.output [[Q]]
hw.module @arm_that_only_sometimes_keeps_a_write(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %w0 = hw.array_inject %m[%x], %d : !hw.array<4xi8>, i2
  %w1 = hw.array_inject %w0[%y], %e : !hw.array<4xi8>, i2
  %w2 = hw.array_inject %m[%y], %d : !hw.array<4xi8>, i2
  %s = comb.mux %b, %w1, %w2 : !hw.array<4xi8>
  %n = comb.mux %a, %s, %w0 : !hw.array<4xi8>
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

// CHECK-LABEL: hw.module @swap(
// CHECK-NEXT: [[X:%.+]] = seq.firmem.read_port %m[%x], clock %clk :
// CHECK-NEXT: [[Y:%.+]] = seq.firmem.read_port %m[%y], clock %clk :
// CHECK-NEXT: %m = seq.firmem 0, 1, old, port_order : <4 x 8>
// CHECK-NEXT: seq.firmem.write_port %m[%x] = [[Y]], clock %clk :
// CHECK-NEXT: seq.firmem.write_port %m[%y] = [[X]], clock %clk :
// CHECK-NEXT: hw.output [[Y]]
hw.module @swap(in %clk : !seq.clock, in %rst : i1, in %a : i1, in %b : i1, in %x : i2, in %y : i2, in %d : i8, in %e : i8, out q : i8) {
  %dx = hw.array_get %m[%x] : !hw.array<4xi8>, i2
  %q = hw.array_get %m[%y] : !hw.array<4xi8>, i2
  %w1 = hw.array_inject %m[%x], %q : !hw.array<4xi8>, i2
  %n = hw.array_inject %w1[%y], %dx : !hw.array<4xi8>, i2
  %m = seq.firreg %n clock %clk : !hw.array<4xi8>
  hw.output %q : i8
}

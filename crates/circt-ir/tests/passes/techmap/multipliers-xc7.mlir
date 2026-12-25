// RUN: opt --technology=technologies/xc7 --passes=map-multipliers,techmap{map=multipliers},remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @accumulate(
// CHECK-DAG: [[OPMODE:%.+]] = hw.constant 37 : i7
// CHECK-DAG: [[ALUMODE:%.+]] = hw.constant 0 : i4
// CHECK: hw.instance "product_0" @DSP48E1<{{.+}}, PREG: i32 = 1, {{.+}}USE_DPORT: none = "FALSE"{{.+}}ALUMODE: [[ALUMODE]]: i4,{{.+}}CEP: %e: i1,{{.+}}OPMODE: [[OPMODE]]: i7,{{.+}}RSTP: %r: i1
hw.module @accumulate(in %clk : !seq.clock, in %a : i16, in %b : i16, in %e : i1, in %r : i1, out y : i16) {
  %c0 = hw.constant 0 : i16
  %p = comb.mul %a, %b : i16
  %s = comb.add %q, %p : i16
  %0 = comb.mux %e, %s, %q : i16
  %q = seq.firreg %0 clock %clk reset sync %r, %c0 : i16
  hw.output %q : i16
}

// CHECK-LABEL: hw.module @difference(
// CHECK-DAG: [[OPMODE:%.+]] = hw.constant 53 : i7
// CHECK-DAG: [[INMODE:%.+]] = hw.constant 12 : i5
// CHECK-DAG: [[ALUMODE:%.+]] = hw.constant 1 : i4
// CHECK: hw.instance "product_0" @DSP48E1<{{.+}}USE_DPORT: none = "TRUE"{{.+}}ALUMODE: [[ALUMODE]]: i4,{{.+}}CARRYIN: %true: i1,{{.+}}INMODE: [[INMODE]]: i5, OPMODE: [[OPMODE]]: i7
hw.module @difference(in %a : i16, in %b : i16, in %c : i16, in %d : i16, out y : i16) {
  %s = comb.sub %d, %a : i16
  %p = comb.mul %s, %b : i16
  %q = comb.sub %p, %c : i16
  hw.output %q : i16
}

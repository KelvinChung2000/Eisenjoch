// RUN: opt --technology=../../technologies/fabulous --passes=legalize-registers,techmap{map=cells},canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @cells(
// CHECK: hw.instance "plain" @LUTFF(
// CHECK: hw.instance "enable" @LUTFF_E(
// CHECK: hw.instance "clear" @LUTFF_SR(
// CHECK: hw.instance "set" @LUTFF_SS(
// CHECK: hw.instance "enable_clear" @LUTFF_ESR(
// CHECK: hw.instance "enable_set" @LUTFF_ESS(
hw.module @cells(in %clk : !seq.clock, in %d : i6, in %e : i1, in %r : i1, out q : i6) {
  %false = hw.constant false
  %true = hw.constant true
  %d0 = comb.extract %d from 0 : (i6) -> i1
  %d1 = comb.extract %d from 1 : (i6) -> i1
  %d2 = comb.extract %d from 2 : (i6) -> i1
  %d3 = comb.extract %d from 3 : (i6) -> i1
  %d4 = comb.extract %d from 4 : (i6) -> i1
  %d5 = comb.extract %d from 5 : (i6) -> i1
  %plain = seq.firreg %d0 clock %clk : i1
  %0 = comb.mux %e, %d1, %enable : i1
  %enable = seq.firreg %0 clock %clk : i1
  %clear = seq.firreg %d2 clock %clk reset sync %r, %false : i1
  %set = seq.firreg %d3 clock %clk reset sync %r, %true : i1
  %1 = comb.mux %e, %d4, %enable_clear : i1
  %enable_clear = seq.firreg %1 clock %clk reset sync %r, %false : i1
  %2 = comb.mux %e, %d5, %enable_set : i1
  %enable_set = seq.firreg %2 clock %clk reset sync %r, %true : i1
  %q = comb.concat %enable_set, %enable_clear, %set, %clear, %enable, %plain : i1, i1, i1, i1, i1, i1
  hw.output %q : i6
}

// RUN: opt --technology=tests/technologies/logic-only --passes=map-shift-registers,remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @row(
// CHECK-NOT: hw.instance
// CHECK-COUNT-3: seq.firreg
hw.module @row(in %clk : !seq.clock, in %d : i1, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  hw.output %r3 : i1
}

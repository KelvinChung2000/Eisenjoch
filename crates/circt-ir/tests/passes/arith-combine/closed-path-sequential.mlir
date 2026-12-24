// RUN: opt --passes=arith-combine %s | FileCheck %s

// CHECK-LABEL: hw.module @closed_path_gives_no_slack(
// CHECK:      [[DIFFERENCE:%.+]] = comb.sub %a, %b : i8
// CHECK:      comb.mux {{.+}}, %a, [[DIFFERENCE]] : i8
hw.module @closed_path_gives_no_slack(in %a : i8, in %b : i8, in %c : i8, in %p : i48, in %q : i48, out y : i8, out slow : i48) {
  %slow = comb.mul %p, %q : i48
  %low = comb.extract %a from 0 : (i8) -> i4
  %back = comb.extract %word from 0 : (i8) -> i4
  %high = comb.xor %back, %low : i4
  %word = comb.concat %high, %low : i4, i4
  %0 = comb.icmp ult %word, %c : i8
  %1 = comb.sub %a, %b : i8
  %2 = comb.mux %0, %a, %1 : i8
  hw.output %2, %slow : i8, i48
}

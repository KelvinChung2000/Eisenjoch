// RUN: opt --technology=../../technologies/xc7 --passes=insert-pads,insert-pads,techmap{map=cells},cse,canonicalize %s | FileCheck %s

hw.module.extern @IBUF(in %i "I" : i1, out "O" : i1)

hw.module @child(in %a : i1, out y : i1) {
  hw.output %a : i1
}

// CHECK-LABEL: hw.module @top(
// CHECK-NEXT: [[OWN:%.+]] = hw.instance "source_pad" @IBUF(I: %own: i1) -> (O: i1)
// CHECK-NEXT: [[CHILD:%.+]] = hw.instance "u" @child(a: [[HIGH:%.+]]: i1) -> (y: i1)
// CHECK-NEXT: [[A0:%.+]] = comb.extract %a from 0 : (i3) -> i1
// CHECK-NEXT: [[LOW:%.+]] = hw.instance "a_pad[0]" @IBUF(I: [[A0]]: i1) -> (O: i1)
// CHECK-NEXT: [[A1:%.+]] = comb.extract %a from 1 : (i3) -> i1
// CHECK-NEXT: hw.instance "a_pad[1]" @IBUF(I: [[A1]]: i1) -> (O: i1)
// CHECK-NEXT: [[A2:%.+]] = comb.extract %a from 2 : (i3) -> i1
// CHECK-NEXT: [[HIGH]] = hw.instance "a_pad[2]" @IBUF(I: [[A2]]: i1) -> (O: i1)
// CHECK-NEXT: hw.instance "unread_pad" @IBUF(I: %unread: i1) -> (O: i1)
// CHECK-NEXT: [[Y0:%.+]] = hw.instance "y_pad[0]" @OBUF(I: [[LOW]]: i1) -> (O: i1)
// CHECK-NEXT: [[Y1:%.+]] = hw.instance "y_pad[1]" @OBUF(I: [[CHILD]]: i1) -> (O: i1)
// CHECK-NEXT: [[Y:%.+]] = comb.concat [[Y1]], [[Y0]] : i1, i1
// CHECK-NEXT: [[Z:%.+]] = hw.instance "z_pad" @OBUF(I: [[OWN]]: i1) -> (O: i1)
// CHECK-NEXT: hw.output [[Y]], [[Z]] : i2, i1
hw.module @top(in %a : i3, in %own : i1, in %unread : i1, out y : i2, out z : i1) {
  %low = comb.extract %a from 0 : (i3) -> i1
  %high = comb.extract %a from 2 : (i3) -> i1
  %buffered = hw.instance "source_pad" @IBUF(I: %own: i1) -> (O: i1)
  %0 = hw.instance "u" @child(a: %high: i1) -> (y: i1)
  %1 = comb.concat %0, %low : i1, i1
  hw.output %1, %buffered : i2, i1
}

module \$adder #(
	parameter FIRST = 0
) (
	input A, B, CARRY, CARRY_IN,
	output [1:0] Y,
	output CARRY_OUT
);
	\$__ICE40_CARRY_WRAPPER #(
		.LUT(16'b0110_1001_1001_0110),
		.I3_IS_CI(1'b1)
	) _TECHMAP_REPLACE_ (
		.A(A),
		.B(B),
		.CI(FIRST ? CARRY : CARRY_IN),
		.I0(1'b0),
		.I3(1'bx),
		.CO(CARRY_OUT),
		.O(Y[0])
	);
	assign Y[1] = CARRY_OUT;
endmodule

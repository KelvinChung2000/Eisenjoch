module \$adder #(
	parameter FIRST = 0
) (
	input [3:0] A, B,
	input CARRY, CARRY_IN,
	output [3:0] Y,
	output CARRY_OUT
);
	wire [2:0] unused;
	CARRY4 _TECHMAP_REPLACE_ (
		.CYINIT(FIRST ? CARRY : 1'b0),
		.CI(FIRST ? 1'b0 : CARRY_IN),
		.DI(A),
		.S(A ^ B),
		.O(Y),
		.CO({CARRY_OUT, unused})
	);
endmodule

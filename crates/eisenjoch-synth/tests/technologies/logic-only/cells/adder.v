/// Four places of a carry chain. Logic cannot read the carry out.
module \$adder (
	input FIRST,
	input [3:0] A, B,
	input CARRY,
	(* chain_in *) input CARRY_IN,
	output [3:0] Y,
	(* chain_out *) output CARRY_OUT
);
	assign {CARRY_OUT, Y} = A + B + (FIRST ? CARRY : CARRY_IN);
endmodule

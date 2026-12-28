/// A place of a carry chain. Logic cannot read its carry.
module \$adder (
	input A, B,
	(* chain_in *) input CARRY_IN,
	output Y,
	(* chain_out *) output CARRY_OUT
);
	assign {CARRY_OUT, Y} = A + B + CARRY_IN;
endmodule

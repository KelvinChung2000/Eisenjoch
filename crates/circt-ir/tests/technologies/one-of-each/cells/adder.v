module \$adder (input A, B, CARRY_IN, output Y, CARRY_OUT);
	assign {CARRY_OUT, Y} = A + B + CARRY_IN;
endmodule

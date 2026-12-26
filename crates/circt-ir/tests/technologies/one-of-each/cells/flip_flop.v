module \$flip_flop #(parameter START = 0) (input CLK, EN, D, output reg Q);
	initial Q = START;
	always @(posedge CLK) if (EN) Q <= D;
endmodule
